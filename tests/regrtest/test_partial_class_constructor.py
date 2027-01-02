"""functools.partial over a Python class, called in a hot loop.

The core loop constructs the instance as a call of the class with the
stored arguments and the call's merged, running its __init__ as an
activation of its own; anything the binding can't take (a missing or
duplicated argument, a class with its own __new__ or a metaclass
__call__) leaves the call to the partial's native __call__.
"""

import functools
import unittest


class Point:
    def __init__(self, x, y=0, *, tag="p"):
        self.x = x
        self.y = y
        self.tag = tag


class Counted:
    made = 0

    def __init__(self, a, b):
        Counted.made += 1
        self.total = a + b


class WithNew:
    def __new__(cls, a, b=1):
        inst = super().__new__(cls)
        inst.seen = (a, b)
        return inst

    def __init__(self, a, b=1):
        self.sum = a + b


class Meta(type):
    def __call__(cls, *args, **kwargs):
        inst = super().__call__(*args, **kwargs)
        inst.via_meta = True
        return inst


class Metered(metaclass=Meta):
    def __init__(self, a, b=0):
        self.a = a
        self.b = b


class Raises:
    def __init__(self, a, b=0):
        if a < 0:
            raise ValueError(a)
        self.a = a


class Swallow:
    def __init__(self, a, b=0):
        self.a = a
        return None


class PartialClassConstructorTest(unittest.TestCase):
    def test_keyword_stored(self):
        make = functools.partial(Point, y=5)
        pts = [make(i) for i in range(300)]
        self.assertEqual([(p.x, p.y, p.tag) for p in pts[:3]], [(0, 5, "p"), (1, 5, "p"), (2, 5, "p")])
        self.assertTrue(all(type(p) is Point for p in pts))

    def test_positional_stored(self):
        make = functools.partial(Point, 7)
        out = []
        for i in range(300):
            out.append(make(i))
        self.assertEqual((out[4].x, out[4].y, out[4].tag), (7, 4, "p"))

    def test_keyword_only_stored(self):
        make = functools.partial(Point, tag="q")
        out = [make(i, i + 1) for i in range(300)]
        self.assertEqual((out[10].x, out[10].y, out[10].tag), (10, 11, "q"))

    def test_side_effects_once_per_call(self):
        Counted.made = 0
        make = functools.partial(Counted, b=2)
        total = 0
        for i in range(400):
            total += make(i).total
        self.assertEqual(Counted.made, 400)
        self.assertEqual(total, sum(range(400)) + 800)

    def test_duplicate_argument_raises(self):
        make = functools.partial(Point, x=1)
        for _ in range(300):
            with self.assertRaises(TypeError):
                make(2)

    def test_missing_argument_raises(self):
        make = functools.partial(Counted, b=1)
        for _ in range(300):
            with self.assertRaises(TypeError):
                make()

    def test_unknown_keyword_raises(self):
        make = functools.partial(Point, z=1)
        for _ in range(300):
            with self.assertRaises(TypeError):
                make(1)

    def test_own_new(self):
        make = functools.partial(WithNew, b=3)
        out = [make(i) for i in range(300)]
        self.assertEqual((out[2].seen, out[2].sum), ((2, 3), 5))

    def test_metaclass_call(self):
        make = functools.partial(Metered, b=4)
        out = [make(i) for i in range(300)]
        self.assertTrue(all(getattr(m, "via_meta", False) for m in out))
        self.assertEqual((out[9].a, out[9].b), (9, 4))

    def test_init_raises(self):
        make = functools.partial(Raises, b=1)
        caught = 0
        for i in range(-150, 150):
            try:
                make(i)
            except ValueError as e:
                self.assertEqual(e.args, (i,))
                caught += 1
        self.assertEqual(caught, 150)

    def test_init_returning_none(self):
        make = functools.partial(Swallow, b=1)
        self.assertEqual(sum(make(i).a for i in range(300)), sum(range(300)))

    def test_rebound_class_attribute(self):
        class Local:
            def __init__(self, x, y=0):
                self.x = x

        make = functools.partial(Local, y=1)
        for i in range(300):
            if i == 150:
                Local.__init__ = lambda self, x, y=0: setattr(self, "x", -x)
            p = make(i)
            if i >= 150:
                self.assertEqual(p.x, -i)
            else:
                self.assertEqual(p.x, i)

    def test_keyword_call_overrides(self):
        make = functools.partial(Point, y=1)
        out = [make(i, y=i * 2) for i in range(300)]
        self.assertEqual((out[5].x, out[5].y), (5, 10))


if __name__ == "__main__":
    unittest.main()
