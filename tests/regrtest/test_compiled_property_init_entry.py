"""Classes whose `__init__` stores through a property setter, built from
compiled code.

Such an `__init__` never fills the instance's own attribute positions, so
warm callers stop trying a store-only build and a leaf evaluation and
enter it framed. The setter must still run for every store, validation
errors must propagate, and a class that later drops the property must
store plainly again.
"""

import unittest


class Celsius:
    def __init__(self, v):
        self.v = v

    @property
    def v(self):
        return self._v

    @v.setter
    def v(self, value):
        if value < -273:
            raise ValueError("below absolute zero")
        self._v = value


class Counted:
    made = 0

    def __init__(self, x, y=1):
        self.x = x
        self.y = y

    @property
    def x(self):
        return self._x

    @x.setter
    def x(self, value):
        Counted.made += 1
        self._x = value * 2


class Desc:
    def __set_name__(self, owner, name):
        self.name = "_" + name

    def __get__(self, obj, owner=None):
        return self if obj is None else getattr(obj, self.name)

    def __set__(self, obj, value):
        setattr(obj, self.name, [value])


class UsesDesc:
    d = Desc()

    def __init__(self, d):
        self.d = d


class Later:
    def __init__(self, v):
        self.v = v


class PropertyInitEntryTests(unittest.TestCase):
    def test_setter_runs(self):
        for i in range(3000):
            c = Celsius(i)
            self.assertEqual((c.v, c._v), (i, i))
            self.assertNotIn("v", vars(c))

    def test_setter_errors(self):
        for i in range(3000):
            Celsius(i)
        with self.assertRaisesRegex(ValueError, "absolute zero"):
            Celsius(-300)
        for i in range(3000):
            if i % 1000 == 999:
                with self.assertRaises(ValueError):
                    Celsius(-1000)
            else:
                self.assertEqual(Celsius(i).v, i)

    def test_setter_side_effects(self):
        before = Counted.made
        for i in range(3000):
            c = Counted(i)
            self.assertEqual((c.x, c.y), (2 * i, 1))
        self.assertEqual(Counted.made - before, 3000)

    def test_custom_data_descriptor(self):
        payload = object()
        for i in range(3000):
            u = UsesDesc(payload)
            self.assertEqual(u.d, [payload])
            self.assertEqual(vars(u), {"_d": [payload]})

    def test_property_added_later(self):
        for i in range(3000):
            self.assertEqual(vars(Later(i)), {"v": i})
        Later.v = property(lambda self: self._v * 10,
                           lambda self, value: setattr(self, "_v", value))
        try:
            for i in range(3000):
                o = Later(i)
                self.assertEqual((o.v, vars(o)), (10 * i, {"_v": i}))
        finally:
            del Later.v
        for i in range(3000):
            self.assertEqual(vars(Later(i)), {"v": i})


if __name__ == "__main__":
    unittest.main()
