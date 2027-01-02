"""Reads through a descriptor written in Python whose `__get__` computes
its answer from its arguments alone see the descriptor, the instance and
the owner class as CPython passes them, before and after the code warms
up, and an instance attribute still shadows a non-data descriptor."""

import unittest

N = 3000


class Const:
    def __get__(self, obj, owner=None):
        return 7


class Echo:
    def __init__(self, tag):
        self.tag = tag

    def __get__(self, obj, owner):
        return (self.tag, obj, owner)


class DataEcho(Echo):
    def __set__(self, obj, value):
        raise AttributeError("read-only")


class FromInstance:
    def __get__(self, obj, owner):
        if obj is None:
            return self
        return obj.base * 2


class Raises:
    def __get__(self, obj, owner):
        raise LookupError("no " + owner.__name__)


class Host:
    c = Const()
    e = Echo("e")
    de = DataEcho("de")
    fi = FromInstance()
    r = Raises()

    def __init__(self, base=1):
        self.base = base


class Child(Host):
    pass


class PureDescriptorGetTests(unittest.TestCase):
    def test_const(self):
        h = Host()
        self.assertEqual(sum(h.c for _ in range(N)), 7 * N)

    def test_arguments(self):
        h, k = Host(), Child()
        out = [h.e for _ in range(N)]
        self.assertEqual(out[-1], ("e", h, Host))
        out = [k.e for _ in range(N)]
        self.assertEqual(out[-1], ("e", k, Child))
        self.assertIs(out[0][1], k)

    def test_data_descriptor(self):
        h = Host()
        self.assertEqual([h.de for _ in range(N)][-1], ("de", h, Host))
        with self.assertRaises(AttributeError):
            h.de = 1

    def test_reads_instance(self):
        hs = [Host(i) for i in range(10)]
        out = [h.fi for _ in range(N // 10) for h in hs]
        self.assertEqual(out[:10], [2 * i for i in range(10)])
        self.assertEqual(sum(out), (N // 10) * 90)

    def test_instance_shadows_non_data(self):
        h = Host()
        seen = []
        for i in range(N):
            if i == N // 2:
                h.__dict__["e"] = "own"
            seen.append(h.e)
        self.assertEqual(seen[N // 2 - 1], ("e", h, Host))
        self.assertEqual(seen[N // 2], "own")
        self.assertEqual(seen[-1], "own")

    def test_data_wins_over_instance_dict(self):
        h = Host()
        h.__dict__["de"] = "own"
        self.assertEqual([h.de for _ in range(N)][-1], ("de", h, Host))

    def test_raises(self):
        h = Child()
        caught = 0
        for _ in range(N // 10):
            try:
                h.r
            except LookupError as e:
                caught += str(e) == "no Child"
        self.assertEqual(caught, N // 10)

    def test_class_change_midway(self):
        class Local:
            d = Const()

        o = Local()
        out = []
        for i in range(N):
            if i == N // 2:
                Local.d = Echo("x")
            out.append(o.d)
        self.assertEqual(out[N // 2 - 1], 7)
        self.assertEqual(out[N // 2], ("x", o, Local))

    def test_class_reads(self):
        self.assertEqual([Host.e for _ in range(N)][-1], ("e", None, Host))
        self.assertIsInstance([Host.fi for _ in range(N)][-1], FromInstance)
        self.assertEqual([Child.c for _ in range(N)][-1], 7)


if __name__ == "__main__":
    unittest.main()
