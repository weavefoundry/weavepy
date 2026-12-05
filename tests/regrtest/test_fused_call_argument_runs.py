"""Calls of small pure functions whose argument runs aren't all plain loads.

The interpreter evaluates `f(a, b)` of a pure leaf function straight from
its operand loads when every argument is a local, a constant or a small
int. A call whose run ends otherwise (keywords, an attribute, an operator)
takes the ordinary call, with the same results.
"""

import unittest


def add(a, b=10):
    return a + b


def first(a, b, c, d, e, f, g, h):
    return a


def neg():
    return -1


class K:
    def m(self, x, y=5):
        return x * y

    @staticmethod
    def s(x, y=2):
        return x - y


class FusedCallArgumentRuns(unittest.TestCase):
    def test_global_function_shapes(self):
        out = []
        o = K()
        o.v = 7
        for i in range(300):
            out.append((
                add(i),
                add(i, 2),
                add(i, b=3),
                add(b=4, a=i),
                add(i, o.v),
                add(i + 1, 2),
                add(i, -i),
                first(i, 1, 2, 3, 4, 5, 6, 7),
                first(i, 1, 2, 3, 4, 5, 6, o.v),
                neg(),
            ))
        for i, row in enumerate(out):
            self.assertEqual(
                row,
                (i + 10, i + 2, i + 3, i + 4, i + 7, i + 3, 0, i, i, -1),
            )

    def test_method_and_static_shapes(self):
        o = K()
        got = []
        for i in range(300):
            got.append((o.m(i), o.m(i, 2), o.m(i, y=3), o.m(i, len("ab")),
                        K.s(i), K.s(i, y=1), K.s(i, i * 2)))
        for i, row in enumerate(got):
            self.assertEqual(row, (i * 5, i * 2, i * 3, i * 2, i - 2, i - 1, -i))

    def test_unbound_local_argument_raises(self):
        def f():
            if False:
                x = 1
            return add(x, 1)

        for _ in range(3):
            with self.assertRaises(UnboundLocalError):
                f()


if __name__ == "__main__":
    unittest.main()
