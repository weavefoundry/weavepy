"""isinstance() called from loops hot enough to be compiled.

A compiled call of the builtin answers in place for the common shapes.
These loops check the answers for exact classes, subclasses, builtin
values, tuples and unions of classes, ABCs and classes with hooks, what
happens when the name is rebound or the check raises, and when the
argument dies at the call.
"""

import abc
import collections.abc
import unittest


class A:
    pass


class B(A):
    pass


class C:
    pass


class Meta(type):
    def __instancecheck__(cls, obj):
        return getattr(obj, "duck", False)


class Duck(metaclass=Meta):
    pass


class Quacker:
    duck = True


class Liar:
    @property
    def __class__(self):
        return A


class Shape(abc.ABC):
    @abc.abstractmethod
    def area(self):
        ...


class Square(Shape):
    def area(self):
        return 1


class Registered:
    pass


Shape.register(Registered)

VALUES = [A(), B(), C(), 3, "s", 2.5, None, [1], (1,), {1: 2}, True, b"x",
          Quacker(), Liar(), Square(), Registered(), A, int]


def count(values, spec, reps):
    t = 0
    for _ in range(reps):
        for v in values:
            if isinstance(v, spec):
                t += 1
    return t


def flags(values, spec):
    out = []
    for v in values:
        out.append(isinstance(v, spec))
    return out


def count_not(values, spec, reps):
    t = 0
    for _ in range(reps):
        for v in values:
            if not isinstance(v, spec):
                t += 1
    return t


def by_index(values, spec, reps):
    t = 0
    n = len(values)
    for i in range(reps * n):
        if isinstance(values[i % n], spec):
            t += i & 1
    return t


class Answers(unittest.TestCase):
    def check(self, spec, want):
        self.assertEqual(flags(VALUES, spec), want)
        for _ in range(3):
            self.assertEqual(count(VALUES, spec, 300), 300 * sum(want))
            misses = len(want) - sum(want)
            self.assertEqual(count_not(VALUES, spec, 300), 300 * misses)
        self.assertEqual(flags(VALUES, spec), want)
        n = len(VALUES)
        odd = sum(i & 1 for i in range(200 * n) if want[i % n])
        self.assertEqual(by_index(VALUES, spec, 200), odd)

    def test_user_class(self):
        want = [True, True] + [False] * 11 + [True] + [False] * 4
        self.check(A, want)

    def test_subclass_only(self):
        self.check(B, [False, True] + [False] * 16)

    def test_builtin_classes(self):
        self.check(int, [v.__class__ in (int, bool) for v in VALUES])
        self.check(str, [type(v) is str for v in VALUES])
        self.check(object, [True] * len(VALUES))
        self.check(type, [type(v) is type for v in VALUES])

    def test_tuples_and_unions(self):
        want = [type(v) in (int, bool, str) for v in VALUES]
        self.check((int, str), want)
        self.check(int | str, want)
        want = [type(v) in (A, B, C, Liar) for v in VALUES]
        self.check((A, C), want)
        self.check(((A,), (C,)), want)
        self.check((), [False] * len(VALUES))

    def test_hooked_class(self):
        self.check(Duck, [type(v) is Quacker for v in VALUES])

    def test_abcs(self):
        self.check(Shape, [type(v) in (Square, Registered) for v in VALUES])
        want = [type(v) in (str, list, tuple, bytes) for v in VALUES]
        self.check(collections.abc.Sequence, want)
        want = [type(v) in (str, list, tuple, dict, bytes) for v in VALUES]
        self.check(collections.abc.Sized, want)

    def test_registered_after_warm_up(self):
        class Late(abc.ABC):
            pass

        objs = [C() for _ in range(40)]
        self.assertEqual(count(objs, Late, 200), 0)
        Late.register(C)
        self.assertEqual(count(objs, Late, 5), 200)


class Rebinding(unittest.TestCase):
    def test_global_name_rebound(self):
        ns = {}
        exec(
            "def f(values, spec, reps):\n"
            "    t = 0\n"
            "    for _ in range(reps):\n"
            "        for v in values:\n"
            "            if isinstance(v, spec):\n"
            "                t += 1\n"
            "    return t\n",
            ns,
        )
        f = ns["f"]
        self.assertEqual(f(VALUES, A, 400), 400 * 3)
        ns["isinstance"] = lambda v, spec: True
        self.assertEqual(f(VALUES, A, 2), 2 * len(VALUES))
        ns["isinstance"] = issubclass
        self.assertEqual(f([A, B, C], A, 3), 6)
        del ns["isinstance"]
        self.assertEqual(f(VALUES, A, 2), 6)

    def test_other_callee_at_the_site(self):
        def run(check, values, spec, reps):
            t = 0
            for _ in range(reps):
                for v in values:
                    if check(v, spec):
                        t += 1
            return t

        self.assertEqual(run(isinstance, VALUES, A, 400), 1200)
        self.assertEqual(run(issubclass, [A, B, C], A, 50), 100)
        self.assertEqual(run(lambda v, s: v is s, [A, B, C], A, 50), 50)
        self.assertEqual(run(isinstance, VALUES, A, 4), 12)


class Raising(unittest.TestCase):
    def test_bad_spec_after_warm_up(self):
        self.assertEqual(count(VALUES, C, 400), 400)
        for bad in (3, "A", (A, 3), [A], None):
            with self.assertRaises(TypeError):
                count(VALUES, bad, 1)
        self.assertEqual(count(VALUES, C, 4), 4)

    def test_hook_raises(self):
        class Fussy(type):
            def __instancecheck__(cls, obj):
                if obj is None:
                    raise ValueError("no None")
                return False

        class F(metaclass=Fussy):
            pass

        self.assertEqual(count([1, "a", 2.0], F, 500), 0)
        with self.assertRaises(ValueError):
            count([1, None], F, 1)


class NoneAsSpec(unittest.TestCase):
    """A bare None is no class; only a union's member means NoneType."""

    def test_isinstance(self):
        for spec in (None, (int, None), (None,), [None]):
            with self.assertRaises(TypeError):
                isinstance("s", spec)
        with self.assertRaises(TypeError):
            isinstance(None, None)
        # (The first match answers before a bad entry is looked at.)
        self.assertIs(isinstance(3, (int, None)), True)
        self.assertIs(isinstance(None, int | None), True)
        self.assertIs(isinstance(3, int | None), True)
        self.assertIs(isinstance("s", int | None), False)
        self.assertIs(isinstance(None, (str, int | None)), True)
        self.assertIs(isinstance(None, type(None)), True)

    def test_issubclass(self):
        for spec in (None, (str, None), (None,), 3, "int"):
            with self.assertRaises(TypeError):
                issubclass(int, spec)
        with self.assertRaises(TypeError):
            issubclass(type(None), (str, None))
        self.assertIs(issubclass(type(None), int | None), True)
        self.assertIs(issubclass(str, int | None), False)
        self.assertIs(issubclass(bool, (str, int | None)), True)
        with self.assertRaises(TypeError):
            issubclass(3, int | None)

    def test_in_a_hot_loop(self):
        def run(values, spec):
            t = 0
            for v in values:
                if isinstance(v, spec):
                    t += 1
            return t

        values = [1, None, "s", 2.0] * 500
        self.assertEqual(run(values, int | None), 1000)
        self.assertEqual(run(values, (str, type(None))), 1000)
        with self.assertRaises(TypeError):
            run(values, None)
        self.assertEqual(run(values, int | None), 1000)


class DyingArguments(unittest.TestCase):
    def test_fresh_instance_is_finalized_at_the_call(self):
        log = []

        class D(A):
            def __init__(self, n):
                self.n = n

            def __del__(self):
                log.append(self.n)

        def run(n):
            t = 0
            for i in range(n):
                if isinstance(D(i), A):
                    t += 1
                if len(log) != i + 1:
                    return ("late", i, len(log))
            return t

        self.assertEqual(run(3000), 3000)
        self.assertEqual(log[:3], [0, 1, 2])

    def test_fresh_values(self):
        def run(n):
            t = 0
            for i in range(n):
                t += isinstance("k%d" % i, str)
                t += isinstance(i * 0.5, float)
                t += isinstance([i], (tuple, list))
                t += isinstance({i}, dict)
                t += isinstance(i * 10**20, int)
            return t

        self.assertEqual(run(3000), 12000)


if __name__ == "__main__":
    unittest.main()
