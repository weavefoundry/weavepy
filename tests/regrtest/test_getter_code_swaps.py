"""A property's getter given new code (or replaced) is what runs next, at
sites that read it through one class or several."""
import unittest

LOOPS = 1500


def make():
    class P:
        def __init__(self):
            self._v = 7

        @property
        def value(self):
            return self._v

    class Q(P):
        pass

    class Other:
        _v = 9

        @property
        def value(self):
            return self._v + 1

    class Hook:
        def __init__(self):
            self._v = 7

        def __getattr__(self, name):
            return self._v

    return P, Q(), Other(), Hook()


def fresh_code(k):
    ns = {}
    exec("def f(self):\n    return %d\n" % k, ns)
    return ns["f"].__code__


def fresh_read():
    # A site of its own for each case.
    ns = {}
    exec("def read(o, n):\n"
         "    t = 0\n"
         "    for _ in range(n):\n"
         "        t += o.value\n"
         "    return t\n", ns)
    return ns["read"]


class Swaps(unittest.TestCase):
    def check(self, pick):
        P, q, other, hook = make()
        p = P()
        read = fresh_read()
        objs = pick(p, q, other, hook)
        for _ in range(2):
            for o in objs:
                self.assertEqual(read(o, LOOPS), LOOPS * o.value)
        getter = P.value.fget
        for k in range(100, 140):
            getter.__code__ = fresh_code(k)
            junk = [fresh_code(i) for i in range(5)]
            self.assertEqual(read(p, 4), 4 * k)
            self.assertEqual(read(q, 4), 4 * k)
            self.assertEqual(read(p, LOOPS), LOOPS * k)
            del junk
        P.value = property(lambda self: self._v * 2)
        self.assertEqual(read(p, 4), 56)
        self.assertEqual(read(q, 4), 56)
        del P.value
        with self.assertRaises(AttributeError):
            read(p, 1)

    def test_one_class(self):
        self.check(lambda p, q, other, hook: [p])

    def test_subclass_too(self):
        self.check(lambda p, q, other, hook: [p, q])

    def test_two_properties(self):
        self.check(lambda p, q, other, hook: [p, other])

    def test_attribute_hook_too(self):
        self.check(lambda p, q, other, hook: [p, hook])

    def test_every_kind(self):
        self.check(lambda p, q, other, hook: [p, q, other, hook])


if __name__ == "__main__":
    unittest.main()
