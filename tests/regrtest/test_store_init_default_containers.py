"""An `__init__` that stores a parameter, or a fresh empty container when
the parameter is `None` (`self.tags = [] if tags is None else tags`, and
`tags if tags is not None else {}`), mid-body or as its last statement,
gives each instance a container of its own for `None` and the object
passed otherwise, falsy ones included, through every call shape."""

import gc
import unittest
import weakref


class Last:
    def __init__(self, x, y=0, tags=None):
        self.x = x
        self.y = y
        self.tags = [] if tags is None else tags


class LastNotNone:
    def __init__(self, x, opts=None):
        self.x = x
        self.opts = opts if opts is not None else {}


class Mid:
    def __init__(self, x, tags=None, index=None):
        self.tags = [] if tags is None else tags
        self.index = index if index is not None else {}
        self.x = x


class KwOnly:
    def __init__(self, x, *, tags=None):
        self.x = x
        self.tags = [] if tags is None else tags


class Slotted:
    __slots__ = ("x", "tags")

    def __init__(self, x, tags=None):
        self.x = x
        self.tags = [] if tags is None else tags


class Prop:
    def __init__(self, x, tags=None):
        self.x = x
        self.tags = [] if tags is None else tags

    @property
    def tags(self):
        return self._tags

    @tags.setter
    def tags(self, v):
        self._tags = ("set", v)


def build(cls, n, *args, **kwargs):
    out = []
    for _ in range(n):
        out.append(cls(*args, **kwargs))
    return out


class DefaultContainerTests(unittest.TestCase):
    def test_last_statement(self):
        objs = []
        for i in range(3000):
            objs.append(Last(i))
        self.assertEqual(objs[7].tags, [])
        self.assertIsNot(objs[7].tags, objs[8].tags)
        objs[7].tags.append(1)
        self.assertEqual(objs[8].tags, [])
        mine = [1, 2]
        for i in range(3000):
            o = Last(i, 1, mine)
        self.assertIs(o.tags, mine)
        empty = []
        self.assertIs(Last(1, 2, empty).tags, empty)
        self.assertEqual(Last(1, 2, 0).tags, 0)
        self.assertEqual(Last(1, 2, "").tags, "")
        self.assertEqual(vars(Last(5)), {"x": 5, "y": 0, "tags": []})
        self.assertEqual(Last(5, tags=(1,)).tags, (1,))

    def test_alternating_branches(self):
        mine = [9]
        for i in range(3000):
            a = Last(i)
            b = Last(i, 0, mine)
            self.assertEqual(a.tags, [])
            self.assertIs(b.tags, mine)
            self.assertEqual(list(vars(a)), ["x", "y", "tags"])
            self.assertEqual(list(vars(b)), ["x", "y", "tags"])

    def test_not_none_form(self):
        for i in range(3000):
            o = LastNotNone(i)
        self.assertEqual(o.opts, {})
        self.assertIsNot(LastNotNone(1).opts, LastNotNone(1).opts)
        d = {"k": 1}
        for i in range(3000):
            o = LastNotNone(i, d)
        self.assertIs(o.opts, d)
        self.assertIs(LastNotNone(1, opts=None).opts.__class__, dict)

    def test_mid_body(self):
        for i in range(3000):
            o = Mid(i)
        self.assertEqual((o.tags, o.index, o.x), ([], {}, 2999))
        t, d = [1], {2: 3}
        for i in range(3000):
            o = Mid(i, t, d)
        self.assertIs(o.tags, t)
        self.assertIs(o.index, d)
        o = Mid(1, index=d)
        self.assertEqual(o.tags, [])
        self.assertIs(o.index, d)
        self.assertEqual(list(vars(o)), ["tags", "index", "x"])

    def test_keyword_only(self):
        for i in range(3000):
            o = KwOnly(i)
        self.assertEqual(o.tags, [])
        t = [3]
        for i in range(3000):
            o = KwOnly(i, tags=t)
        self.assertIs(o.tags, t)

    def test_slots(self):
        for i in range(3000):
            o = Slotted(i)
        self.assertEqual((o.x, o.tags), (2999, []))
        t = [1]
        self.assertIs(Slotted(1, t).tags, t)
        self.assertFalse(hasattr(o, "__dict__"))

    def test_property_setter_runs(self):
        for i in range(3000):
            o = Prop(i)
        self.assertEqual(o.tags, ("set", []))
        self.assertEqual(Prop(1, 5).tags, ("set", 5))

    def test_cycles_and_lifetimes(self):
        class Holder:
            pass

        for i in range(3000):
            o = Last(i)
            o.tags.append(o)
        ref = weakref.ref(o)
        del o
        gc.collect()
        self.assertIsNone(ref())
        h = Holder()
        ref = weakref.ref(h)
        objs = [Last(i, 0, h) for i in range(3000)]
        del h
        self.assertIsNotNone(ref())
        del objs
        gc.collect()
        self.assertIsNone(ref())

    def test_errors(self):
        for i in range(3000):
            Last(i)
        with self.assertRaises(TypeError):
            Last()
        with self.assertRaises(TypeError):
            Last(1, 2, 3, 4)
        with self.assertRaises(TypeError):
            Last(1, nope=2)

    def test_init_replaced(self):
        class C:
            def __init__(self, tags=None):
                self.tags = [] if tags is None else tags

        for _ in range(3000):
            self.assertEqual(C().tags, [])

        def init(self, tags=None):
            self.tags = "replaced"

        C.__init__ = init
        self.assertEqual(C().tags, "replaced")


if __name__ == "__main__":
    unittest.main()
