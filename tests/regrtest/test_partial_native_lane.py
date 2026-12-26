"""A compiled call site that settled on a builtin through a
`functools.partial` of it (`partial(operator.add, 3)(i)`): the stored
argument comes first, a raising call raises, and a site that then sees a
different partial, a partial with no stored argument, two stored
arguments, keywords, a subclass with its own `__call__`, or the builtin
itself gets the same results as the full call."""

import functools
import operator
import unittest

N = 3000


def call_each(f, xs):
    out = []
    for x in xs:
        out.append(f(x))
    return out


class PartialNativeLaneTests(unittest.TestCase):
    def test_stored_argument_first(self):
        sub = functools.partial(operator.sub, 100)
        self.assertEqual(call_each(sub, range(N)), [100 - i for i in range(N)])
        add3 = functools.partial(operator.add, 3)
        self.assertEqual(call_each(add3, range(N)), [i + 3 for i in range(N)])

    def test_raises(self):
        add3 = functools.partial(operator.add, 3)
        call_each(add3, range(N))
        with self.assertRaises(TypeError):
            call_each(add3, [1, "a"])
        self.assertEqual(call_each(add3, [1.5]), [4.5])

    def test_site_sees_other_callees(self):
        add3 = functools.partial(operator.add, 3)
        call_each(add3, range(N))
        mul2 = functools.partial(operator.mul, 2)
        self.assertEqual(call_each(mul2, [1, 2]), [2, 4])
        neg = functools.partial(operator.neg)
        self.assertEqual(call_each(neg, [1, 2]), [-1, -2])
        self.assertEqual(call_each(operator.not_, [0, 1]), [True, False])
        three = functools.partial(operator.add, "a")
        self.assertEqual(call_each(three, ["b", "c"]), ["ab", "ac"])

    def test_two_stored_arguments_and_keywords(self):
        add3 = functools.partial(operator.add, 3)
        call_each(add3, range(N))
        pw = functools.partial(pow, 2, 5)
        self.assertEqual(call_each(pw, [3, 7]), [2, 4])
        kw = functools.partial(int, base=2)
        self.assertEqual(call_each(kw, ["101", "11"]), [5, 3])

    def test_subclass_call(self):
        class P(functools.partial):
            def __call__(self, *args):
                return ("sub", functools.partial.__call__(self, *args))

        add3 = functools.partial(operator.add, 3)
        call_each(add3, range(N))
        p = P(operator.add, 3)
        self.assertEqual(call_each(p, [1, 2]), [("sub", 4), ("sub", 5)])

    def test_operands_released(self):
        class Box:
            def __init__(self, v):
                self.v = v

            def __add__(self, other):
                return self.v + other

        import weakref

        b = Box(1)
        r = weakref.ref(b)
        addb = functools.partial(operator.add, b)
        self.assertEqual(call_each(addb, range(N))[-1], N)
        del addb, b
        self.assertIsNone(r())


if __name__ == "__main__":
    unittest.main()
