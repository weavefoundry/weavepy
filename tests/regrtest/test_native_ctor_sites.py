"""Calls of classes with native constructors at warm call sites.

A call site that constructed a natively served class (`OrderedDict()`,
`itemgetter(1)`, `defaultdict(list)`, `deque(xs)`, `partial(f, x)`,
`BytesIO(b)`) calls its constructor directly once warm. These tests
check the instances such sites build, a site whose callee changes to a
subclass or another class, and the errors the full call raises.
"""

import collections
import functools
import io
import operator
import unittest

N = 3000


def make(cls, *args):
    return cls(*args)


class NativeCtorSiteTests(unittest.TestCase):
    def test_instances(self):
        for _ in range(N):
            od = collections.OrderedDict()
            ig = operator.itemgetter(1)
            ag = operator.attrgetter("real")
            dd = collections.defaultdict(list)
            dq = collections.deque([1, 2])
            p = functools.partial(max, 3)
            b = io.BytesIO(b"ab")
        self.assertEqual(list(od.items()), [])
        self.assertEqual(ig((5, 6)), 6)
        self.assertEqual(ag(4), 4)
        dd["k"].append(1)
        self.assertEqual(dd, {"k": [1]})
        self.assertEqual(list(dq), [1, 2])
        self.assertEqual(p(1), 3)
        self.assertEqual(b.read(), b"ab")

    def test_fresh_each_call(self):
        seen = []
        for _ in range(N):
            od = collections.OrderedDict()
            od["a"] = len(seen)
            seen.append(od)
        self.assertEqual(len({id(o) for o in seen}), N)
        self.assertEqual(seen[-1]["a"], N - 1)

    def test_changing_callee(self):
        class Sub(collections.OrderedDict):
            def __init__(self):
                super().__init__()
                self.tag = "sub"

        classes = [collections.OrderedDict, Sub, collections.deque, collections.defaultdict, dict]
        for _ in range(N // len(classes)):
            built = [make(c) for c in classes]
            self.assertIs(type(built[0]), collections.OrderedDict)
            self.assertEqual(built[1].tag, "sub")
            self.assertIs(type(built[2]), collections.deque)
            self.assertIsNone(built[3].default_factory)
            self.assertEqual(built[4], {})

    def test_errors(self):
        for _ in range(N):
            make(operator.itemgetter, 1)
        with self.assertRaises(TypeError):
            make(operator.itemgetter)
        with self.assertRaises(TypeError):
            make(collections.defaultdict, 5)
        with self.assertRaises(TypeError):
            make(functools.partial)
        with self.assertRaises(TypeError):
            make(collections.OrderedDict, 1, 2)
        self.assertEqual(make(operator.itemgetter, 0)([7]), 7)

    def test_ordered_dict_keywords(self):
        OD = collections.OrderedDict
        for _ in range(N):
            od = OD(b=2, a=1)
            od2 = OD([("x", 0), ("a", 9)], a=1, c=3)
            od3 = OD({"q": 1}, r=2)
        self.assertEqual(list(od.items()), [("b", 2), ("a", 1)])
        self.assertEqual(list(od2.items()), [("x", 0), ("a", 1), ("c", 3)])
        self.assertEqual(list(od3.items()), [("q", 1), ("r", 2)])
        od.move_to_end("b")
        self.assertEqual(list(od), ["a", "b"])
        self.assertEqual(od, OD(a=1, b=2))
        self.assertNotEqual(list(od), list(OD(b=2, a=1)))

        class Sub(OD):
            def __setitem__(self, k, v):
                super().__setitem__(k, v * 10)

        self.assertEqual(Sub(a=1)["a"], 10)
        self.assertEqual(Sub([("a", 1)], b=2), {"a": 10, "b": 20})
        with self.assertRaises(TypeError):
            OD([1, 2], a=1)
        with self.assertRaises(TypeError):
            OD({}, {}, a=1)
        self.assertEqual(OD(other=1, self=2), {"other": 1, "self": 2})

    def test_arguments_kept(self):
        xs = [1, 2, 3]
        for _ in range(N):
            dq = make(collections.deque, xs)
        xs.append(4)
        self.assertEqual(list(dq), [1, 2, 3])
        key = object()
        for _ in range(N):
            ig = make(operator.itemgetter, key)
        self.assertEqual(ig({key: "v"}), "v")


if __name__ == "__main__":
    unittest.main()
