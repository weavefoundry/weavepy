"""Polymorphic field reads and class constants in compiled code.

A base class's method reading `self.x` of two or more subclasses' instances
(each class with its own layout of the inherited fields), a field read off
a value on the stack (`self.v.value`), and `Cls.CONST` read in an inlined
body, which may come straight off the attribute site's cache with the
global's load. Each must see stores, deletions, shadowing, published
`__dict__`s, a third and fourth class, and a rebound global or constant,
run long enough to compile.
"""

import unittest

N = 6000


class Box:
    def __init__(self, value):
        self.value = value


class Base:
    def __init__(self, a, b):
        self.a = a
        self.b = b
        self.d = 1

    def pick(self):
        if self.d == 1:
            return self.a
        return self.b

    def both(self):
        return self.a + self.b


class Left(Base):
    pass


class Right(Base):
    def __init__(self, a, b):
        self.extra = 0
        Base.__init__(self, a, b)


class Third(Base):
    def __init__(self, a, b):
        self.z = 9
        self.y = 8
        Base.__init__(self, a, b)


class Fourth(Base):
    __slots__ = ("a", "b", "d")


def through(o):
    return o.pick() + o.both()


def walk(objs):
    t = 0
    for o in objs:
        t += through(o)
    return t


class Tag:
    def __init__(self, value):
        self.tag = "t"
        self.value = value


class Holder:
    def __init__(self, v):
        self.v = v

    def total(self):
        return self.v.value


class Pair(Holder):
    def __init__(self, v, w):
        self.w = w
        Holder.__init__(self, v)

    def total(self):
        return self.v.value + self.w.value


class Solo(Holder):
    pass


def totals(objs):
    t = 0
    for o in objs:
        t += o.total()
    return t


class Direction:
    NONE = 0
    FORWARD = 1
    BACKWARD = -1


class Step:
    def __init__(self, d):
        self.d = d

    def forward(self):
        return self.d == Direction.FORWARD

    def code(self):
        return Direction.BACKWARD


def count_forward(steps):
    n = 0
    for s in steps:
        if s.forward():
            n += 1
        n += s.code()
    return n


def expect_walk(objs):
    t = 0
    for o in objs:
        p = o.a if o.d == 1 else o.b
        t += p + o.a + o.b
    return t


class PolyFieldTests(unittest.TestCase):
    def test_two_classes(self):
        objs = [Left(1, 2), Right(3, 4)] * 4
        for _ in range(N):
            self.assertEqual(walk(objs), expect_walk(objs))

    def test_stores_seen(self):
        objs = [Left(1, 2), Right(3, 4)] * 4
        for i in range(N):
            objs[i % 8].a = i
            objs[(i + 3) % 8].d = i % 2
            self.assertEqual(walk(objs), expect_walk(objs))

    def test_third_and_fourth_class(self):
        objs = [Left(1, 2), Right(3, 4)] * 4
        for _ in range(N):
            walk(objs)
        more = objs + [Third(5, 6), Fourth(7, 8), Third(9, 10)]
        for _ in range(N // 4):
            self.assertEqual(walk(more), expect_walk(more))

    def test_deleted_field_raises(self):
        objs = [Left(1, 2), Right(3, 4)] * 4
        for _ in range(N):
            walk(objs)
        victim = Right(5, 6)
        del victim.b
        with self.assertRaises(AttributeError):
            walk(objs + [victim])
        victim.b = 7
        self.assertEqual(walk(objs + [victim]), expect_walk(objs + [victim]))

    def test_published_dict(self):
        objs = [Left(1, 2), Right(3, 4)] * 4
        for _ in range(N):
            walk(objs)
        vars(objs[1])["a"] = 100
        objs[2].__dict__.update(b=50)
        for _ in range(100):
            self.assertEqual(walk(objs), expect_walk(objs))

    def test_class_attribute_shadowing(self):
        # (Classes of its own: a property turns its sites into property
        # sites for good.)
        class B2:
            def __init__(self, a, b):
                self.a = a
                self.b = b

            def get(self):
                return self.a + self.b

        class L2(B2):
            pass

        class R2(B2):
            pass

        def run(objs):
            t = 0
            for o in objs:
                t += o.get()
            return t

        objs = [L2(1, 2), R2(3, 4)] * 4
        for _ in range(N):
            self.assertEqual(run(objs), 40)
        # A data descriptor on one class takes over its reads.
        R2.a = property(lambda self: 1000)
        self.assertEqual(run(objs), 4 * (3 + 1004))
        del R2.a
        self.assertEqual(run(objs), 40)

    def test_field_off_stack(self):
        objs = [Pair(Box(1), Tag(2)), Solo(Tag(3)), Solo(Box(4))] * 3
        for _ in range(N):
            self.assertEqual(totals(objs), 3 * 10)
        objs[0].v = Box(10)
        objs[1].v.value = 20
        self.assertEqual(totals(objs), 3 * (12 + 20 + 4))
        del objs[2].v.value
        with self.assertRaises(AttributeError):
            totals(objs)

    def test_field_off_stack_released(self):
        import weakref

        boxes = [Box(i) for i in range(8)]
        refs = [weakref.ref(b) for b in boxes]
        objs = [Pair(boxes[i], boxes[i + 1]) if i % 2 else Solo(boxes[i])
                for i in range(7)]
        objs.append(Solo(Tag(1)))
        for _ in range(N):
            totals(objs)
        del boxes
        for o in objs:
            o.v = None
            if isinstance(o, Pair):
                o.w = None
        self.assertEqual([r() for r in refs], [None] * 8)

    def test_class_constant(self):
        steps = [Step(1), Step(0), Step(-1)]
        for _ in range(N):
            self.assertEqual(count_forward(steps), 1 - 3)

    def test_class_constant_rebound(self):
        steps = [Step(1), Step(0), Step(-1)]
        for _ in range(N):
            count_forward(steps)
        old = Direction.FORWARD, Direction.BACKWARD
        try:
            Direction.FORWARD = 0
            Direction.BACKWARD = -5
            self.assertEqual(count_forward(steps), 1 - 15)
        finally:
            Direction.FORWARD, Direction.BACKWARD = old
        self.assertEqual(count_forward(steps), 1 - 3)

    def test_global_rebound(self):
        global Direction
        steps = [Step(1), Step(0), Step(-1)]
        for _ in range(N):
            count_forward(steps)
        saved = Direction

        class Other:
            FORWARD = -1
            BACKWARD = 2

        try:
            Direction = Other
            self.assertEqual(count_forward(steps), 1 + 6)

            class Plain:
                pass

            inst = Plain()
            inst.FORWARD = 0
            inst.BACKWARD = 1
            Direction = inst
            self.assertEqual(count_forward(steps), 1 + 3)
            Direction = Plain
            with self.assertRaises(AttributeError):
                count_forward(steps)
        finally:
            Direction = saved
        self.assertEqual(count_forward(steps), 1 - 3)


if __name__ == "__main__":
    unittest.main()
