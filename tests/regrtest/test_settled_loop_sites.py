"""A loop site that settled on one iterable kind, then sees another, and
metaclass calls whose answer is remembered per metaclass."""

import abc
import enum
import gc
import unittest
import weakref


def total(seq):
    s = 0
    for x in seq:
        s += x
    return s


def collect(seq):
    out = []
    for x in seq:
        out.append(x)
    return out


def gen(n):
    for i in range(n):
        yield i


class LoopSiteTests(unittest.TestCase):
    def test_list_site_sees_other_kinds(self):
        xs = list(range(10))
        for _ in range(3000):
            self.assertEqual(total(xs), 45)
        self.assertEqual(total((1, 2, 3)), 6)
        self.assertEqual(total(range(5)), 10)
        self.assertEqual(total(gen(5)), 10)
        self.assertEqual(total({1: "a", 2: "b"}), 3)
        self.assertEqual(total({4, 5}), 9)
        self.assertEqual(total(iter([7, 8])), 15)
        self.assertEqual(total([]), 0)
        self.assertEqual(total(xs), 45)

    def test_range_site_sees_other_kinds(self):
        for _ in range(3000):
            self.assertEqual(total(range(10)), 45)
        self.assertEqual(total(range(10, 0, -2)), 30)
        self.assertEqual(total([1, 2]), 3)
        self.assertEqual(total((3, 4)), 7)
        self.assertEqual(total(gen(3)), 3)
        self.assertEqual(total(range(2**70, 2**70 + 2)), 2 * 2**70 + 1)
        self.assertEqual(total(range(10)), 45)

    def test_tuple_site_sees_other_kinds(self):
        t = tuple(range(10))
        for _ in range(3000):
            self.assertEqual(total(t), 45)
        self.assertEqual(total([5, 6]), 11)
        self.assertEqual(total(range(4)), 6)
        self.assertEqual(total(x for x in (1, 2)), 3)
        self.assertEqual(total(t), 45)

    def test_heap_items_and_mutation(self):
        words = ["alpha", "beta", "gamma"]
        for _ in range(3000):
            self.assertEqual(collect(words), words)
        xs = [object(), "s", 1.5, [1]]
        self.assertEqual(collect(xs), xs)
        self.assertEqual(collect("abc"), ["a", "b", "c"])
        self.assertEqual(collect(b"ab"), [97, 98])

        def grow(xs):
            n = 0
            for x in xs:
                n += 1
                if len(xs) < 6:
                    xs.append(x)
            return n

        self.assertEqual(grow([1, 2, 3]), 6)

    def test_loop_body_never_run_before_compile(self):
        def maybe(seq, on):
            s = 0
            if on:
                for x in seq:
                    s += x
            return s

        for _ in range(5000):
            self.assertEqual(maybe([1, 2], False), 0)
        self.assertEqual(maybe([1, 2], True), 3)
        self.assertEqual(maybe(range(4), True), 6)
        self.assertEqual(maybe((5,), True), 5)
        self.assertEqual(maybe(gen(3), True), 3)


class Counting(type):
    calls = 0

    def __call__(cls, *args, **kwargs):
        Counting.calls += 1
        return super().__call__(*args, **kwargs)


class MetaCallMemoTests(unittest.TestCase):
    def test_enum_value_and_missing(self):
        class Color(enum.Enum):
            RED = 1
            GREEN = 2

            @classmethod
            def _missing_(cls, value):
                if value == 0:
                    return cls.RED
                return None

        for _ in range(3000):
            self.assertIs(Color(1), Color.RED)
        self.assertIs(Color(2), Color.GREEN)
        self.assertIs(Color(Color.GREEN), Color.GREEN)
        self.assertIs(Color(0), Color.RED)
        with self.assertRaises(ValueError):
            Color(3)

    def test_enum_meta_subclass_call(self):
        seen = []

        class Meta(enum.EnumType):
            def __call__(cls, *args, **kwargs):
                seen.append(args)
                return super().__call__(*args, **kwargs)

        class E(enum.Enum, metaclass=Meta):
            A = 1

        for _ in range(3000):
            self.assertIs(E(1), E.A)
        self.assertEqual(len(seen), 3000)

    def test_flag_composite(self):
        class F(enum.IntFlag):
            A = 1
            B = 2

        for _ in range(3000):
            self.assertEqual(F(3), F.A | F.B)
        self.assertIn(F.A, F(3))

    def test_alternating_metaclasses(self):
        class Base(abc.ABC):
            def __init__(self, v):
                self.v = v

        class Counted(metaclass=Counting):
            def __init__(self, v):
                self.v = v

        class Color(enum.Enum):
            RED = 1

        Counting.calls = 0
        for i in range(3000):
            self.assertEqual(Base(i).v, i)
            self.assertEqual(Counted(i).v, i)
            self.assertIs(Color(1), Color.RED)
        self.assertEqual(Counting.calls, 3000)

    def test_call_added_after_decline(self):
        class Meta(type):
            pass

        class C(metaclass=Meta):
            pass

        for _ in range(3000):
            self.assertIsInstance(C(), C)
        Meta.__call__ = lambda cls, *a: ("meta", a)
        self.assertEqual(C(1), ("meta", (1,)))
        del Meta.__call__
        self.assertIsInstance(C(), C)

    def test_call_replaced(self):
        class Meta(type):
            def __call__(cls, *args):
                return "first"

        class C(metaclass=Meta):
            pass

        for _ in range(3000):
            self.assertEqual(C(), "first")
        Meta.__call__ = lambda cls, *args: "second"
        self.assertEqual(C(), "second")

    def test_metaclass_can_die(self):
        def make():
            class Meta(type):
                def __call__(cls, *args):
                    return super().__call__(*args)

            class C(metaclass=Meta):
                pass

            for _ in range(100):
                C()
            return weakref.ref(Meta)

        ref = make()
        gc.collect()
        gc.collect()
        self.assertIsNone(ref())


if __name__ == "__main__":
    unittest.main()
