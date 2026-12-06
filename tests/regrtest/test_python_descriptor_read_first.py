"""Reads through Python descriptors, their `__get__` called first.

A compiled read site that has called a descriptor's `__get__` calls it
ahead of the lanes for instance fields, slots, and class values. Each
case runs hot and must agree with CPython: `functools.cached_property`
on fresh and cached instances, data and non-data descriptors, instances
that shadow a non-data descriptor, a site that alternates between a
descriptor class and a plain one, a class whose descriptor is replaced,
and a `__get__` that raises.
"""

import functools
import unittest

N = 2000
calls = []


class Const:
    def __init__(self, v):
        self.v = v

    def __get__(self, inst, owner=None):
        return self.v if inst is not None else self


class Data(Const):
    def __set__(self, inst, value):
        calls.append(value)


class Raising:
    def __get__(self, inst, owner=None):
        raise KeyError("no")


class CP:
    @functools.cached_property
    def v(self):
        calls.append(1)
        return 42


class WithNonData:
    x = Const(7)


class WithData:
    x = Data(8)


class Plain:
    def __init__(self):
        self.x = 9


class Boom:
    x = Raising()


def read_x(o):
    return o.x


class PythonDescriptorReadFirstTests(unittest.TestCase):
    def test_cached_property_fresh_and_cached(self):
        def run():
            del calls[:]
            total = 0
            for i in range(N):
                total += CP().v
            c = CP()
            for i in range(N):
                total += c.v
            return total, len(calls)

        self.assertEqual(run(), (42 * 2 * N, N + 1))

    def test_data_and_non_data(self):
        a, b = WithNonData(), WithData()
        b.__dict__["x"] = "ignored"

        def run():
            out = None
            for i in range(N):
                out = (a.x, b.x, read_x(a), read_x(b))
            return out

        self.assertEqual(run(), (7, 8, 7, 8))

    def test_instance_shadows_non_data(self):
        def run():
            out = []
            for i in range(N):
                o = WithNonData()
                if i % 3 == 0:
                    o.x = "own"
                out.append(o.x)
            return out[:4], out.count("own")

        self.assertEqual(run(), (["own", 7, 7, "own"], (N + 2) // 3))

    def test_alternating_classes(self):
        objs = [WithNonData(), Plain(), WithData(), Plain()]

        def run():
            out = None
            for i in range(N):
                out = [read_x(o) for o in objs]
            return out

        self.assertEqual(run(), [7, 9, 8, 9])

    def test_descriptor_replaced(self):
        class K:
            x = Const(1)

        k = K()

        def run():
            out = []
            for i in range(N):
                if i == N // 2:
                    K.x = 5
                elif i == 3 * N // 4:
                    K.x = Const(6)
                out.append(read_x(k))
            return out[0], out[N // 2], out[-1]

        self.assertEqual(run(), (1, 5, 6))

    def test_get_raises(self):
        def run():
            caught = 0
            for i in range(N):
                try:
                    read_x(Boom())
                except KeyError:
                    caught += 1
            return caught

        self.assertEqual(run(), N)


if __name__ == "__main__":
    unittest.main()
