"""Methods that return a new instance of a plain class (`return V(self.x
+ o.x)`) called from native code in hot loops (`sum`, `reduce`, `sorted`
keys, operators): the instances built, their classes, fields and
finalizers as CPython runs them."""

import functools
import operator
import unittest

N = 2000


class V:
    __slots__ = ("x",)

    def __init__(self, x):
        self.x = x

    def __add__(self, o):
        return V(self.x + o.x)

    def __radd__(self, o):
        if o == 0:
            return self
        return NotImplemented


class D:
    def __init__(self, x, tag="d"):
        self.x = x
        self.tag = tag

    def __add__(self, o):
        return D(self.x + o.x)

    def __mul__(self, k):
        return D(self.x * k, "m")


class Dying:
    log = []

    def __init__(self, x):
        self.x = x

    def __add__(self, o):
        return Dying(self.x + o.x)

    def __del__(self):
        Dying.log.append(self.x)


class Checked:
    def __init__(self, x):
        self.x = x

    @property
    def x(self):
        return self._x

    @x.setter
    def x(self, v):
        if v < 0:
            raise ValueError("negative")
        self._x = v

    def __add__(self, o):
        return Checked(self.x + o.x)


class Made:
    count = 0

    def __new__(cls, x):
        Made.count += 1
        return super().__new__(cls)

    def __init__(self, x):
        self.x = x

    def __add__(self, o):
        return Made(self.x + o.x)


class Sub(V):
    __slots__ = ()

    def __add__(self, o):
        return Sub(self.x - o.x)


class LeafCtorTest(unittest.TestCase):
    def test_sum_slots(self):
        vs = [V(i) for i in range(10)]
        z = V(0)
        for _ in range(N):
            r = sum(vs, z)
            self.assertIs(type(r), V)
            self.assertEqual(r.x, 45)
            r = sum(vs)
            self.assertEqual(r.x, 45)

    def test_reduce_dict_class(self):
        ds = [D(i) for i in range(10)]
        for _ in range(N):
            r = functools.reduce(operator.add, ds)
            self.assertEqual((type(r), r.x, r.tag), (D, 45, "d"))
            r = functools.reduce(operator.mul, [2, 3], ds[1])
            self.assertEqual((r.x, r.tag), (6, "m"))
            self.assertEqual(sorted(vars(r)), ["tag", "x"])

    def test_fresh_instances(self):
        vs = [V(1), V(2)]
        seen = set()
        keep = []
        for _ in range(N):
            r = vs[0] + vs[1]
            keep.append(r)
            seen.add(id(r))
        self.assertEqual(len(seen), N)
        self.assertTrue(all(r.x == 3 for r in keep))

    def test_finalizers(self):
        Dying.log.clear()
        a, b = Dying(1), Dying(2)
        for i in range(N):
            r = sum([a, b], Dying(0))
            self.assertEqual(r.x, 3)
        del r
        # The partial sum dies at the second addition, the start as the
        # call returns, and each result as the next replaces it.
        want = []
        for i in range(N):
            want += [1, 0] if i == 0 else [1, 0, 3]
        self.assertEqual(Dying.log, want + [3])

    def test_setter_init(self):
        cs = [Checked(1), Checked(2)]
        for _ in range(N):
            self.assertEqual(functools.reduce(operator.add, cs).x, 3)
            self.assertEqual(functools.reduce(operator.add, cs)._x, 3)
        bad = Checked(1)
        bad._x = -5
        with self.assertRaises(ValueError):
            bad + Checked(1)

    def test_custom_new(self):
        ms = [Made(1), Made(2), Made(3)]
        Made.count = 0
        for _ in range(N):
            self.assertEqual(functools.reduce(operator.add, ms).x, 6)
        self.assertEqual(Made.count, 2 * N)

    def test_subclass(self):
        ss = [Sub(10), Sub(3)]
        for _ in range(N):
            r = functools.reduce(operator.add, ss)
            self.assertIs(type(r), Sub)
            self.assertEqual(r.x, 7)

    def test_rebound_class(self):
        global V
        vs = [V(1), V(2)]
        old = V
        try:
            for i in range(N):
                if i == N // 2:
                    V = D
                r = vs[0] + vs[1]
                self.assertIs(type(r), old if i < N // 2 else D)
        finally:
            V = old

    def test_wrong_arity(self):
        class P:
            def __init__(self, x):
                self.x = x

            def __add__(self, o):
                return P(self.x, o.x)

        a = P(1)
        for _ in range(50):
            with self.assertRaises(TypeError):
                a + a

    def test_sorted_key(self):
        vs = [V(i) for i in range(10, 0, -1)]
        for _ in range(N // 10):
            r = sorted(vs, key=lambda v: V(-v.x).x)
            self.assertEqual([v.x for v in r], list(range(10, 0, -1)))


if __name__ == "__main__":
    unittest.main()
