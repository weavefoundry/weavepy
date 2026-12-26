"""Explicit dunder method calls (`d.__getitem__(k)`, `d.__setitem__(k, v)`)
on instances of builtin subclasses in warm loops: `__missing__` and
`default_factory`, instance attributes that shadow the method, class
patches mid-loop, and several classes at one site."""

import collections
import unittest

N = 600


class D(dict):
    pass


class M(dict):
    def __missing__(self, key):
        return ("missing", key)


class L(list):
    pass


def get_all(objs, key):
    return [o.__getitem__(key) for o in objs]


class ExplicitDunderTest(unittest.TestCase):
    def test_setitem_and_getitem(self):
        d = D()
        dd = collections.defaultdict(int)
        od = collections.OrderedDict()
        for i in range(N):
            d.__setitem__(i % 7, i)
            dd.__setitem__("k", dd.__getitem__("k") + 1)
            od.__setitem__(i % 3, i)
            self.assertEqual(d.__getitem__(i % 7), i)
        self.assertEqual(dd["k"], N)
        self.assertEqual(list(od), [0, 1, 2])
        self.assertEqual(len(d), 7)

    def test_missing_and_default_factory(self):
        m = M(a=1)
        dd = collections.defaultdict(list)
        out = []
        for i in range(N):
            out.append(m.__getitem__("a" if i % 2 else i))
            dd.__getitem__(i % 4).append(i)
        self.assertEqual(out[:4], [("missing", 0), 1, ("missing", 2), 1])
        self.assertEqual(len(m), 1)
        self.assertEqual(sorted(dd), [0, 1, 2, 3])
        self.assertEqual(len(dd[0]), N // 4)
        d = D()
        for i in range(N):
            with self.assertRaises(KeyError):
                d.__getitem__(i)

    def test_list_subclass(self):
        xs = L(range(5))
        total = 0
        for i in range(N):
            xs.__setitem__(i % 5, i)
            total += xs.__getitem__(i % 5)
            self.assertEqual(xs.__len__(), 5)
            self.assertTrue(xs.__contains__(i))
        self.assertEqual(total, sum(range(N)))
        with self.assertRaises(IndexError):
            xs.__getitem__(9)

    def test_sequence_subclass_getitem(self):
        class T(tuple):
            pass

        class G(list):
            def __getitem__(self, i):
                return ("own", i)

        class Late(list):
            pass

        xs, ts, gs, late = L([1, 2, 3]), T((4, 5)), G([7]), Late([8, 9])
        for i in range(N):
            self.assertEqual(xs.__getitem__(i % 3), i % 3 + 1)
            self.assertEqual(xs.__getitem__(-1), 3)
            self.assertEqual(ts.__getitem__(i % 2), 4 + i % 2)
            self.assertEqual(xs.__getitem__(slice(0, 2)), [1, 2])
            self.assertEqual(gs.__getitem__(i), ("own", i))
            self.assertEqual(list.__getitem__(gs, 0), 7)
            if i == N // 2:
                Late.__getitem__ = lambda self, i: "late"
            self.assertEqual(late.__getitem__(0), 8 if i < N // 2 else "late")
            with self.assertRaises(IndexError):
                ts.__getitem__(2)
            with self.assertRaises(TypeError):
                xs.__getitem__("a")
        with self.assertRaises(TypeError):
            list.__getitem__(ts, 0)

    def test_instance_attribute_shadows(self):
        d = D(k=1)
        seen = []
        for i in range(N):
            if i == N // 2:
                d.__getitem__ = lambda key: "shadow"
            seen.append(d.__getitem__("k"))
        self.assertEqual(seen[N // 2 - 1], 1)
        self.assertEqual(seen[N // 2], "shadow")
        self.assertEqual(d["k"], 1)

    def test_class_patched_mid_loop(self):
        class P(dict):
            pass

        p = P(k=1)
        seen = []
        for i in range(N):
            if i == N // 2:
                P.__getitem__ = lambda self, key: "patched"
            seen.append(p.__getitem__("k"))
            p.__setitem__("k", 1)
        self.assertEqual(seen[N // 2 - 1], 1)
        self.assertEqual(seen[-1], "patched")
        self.assertEqual(p["k"], "patched")

    def test_several_classes_at_one_site(self):
        objs = [D(k=1), M(), collections.defaultdict(lambda: 3), {"k": 4},
                collections.OrderedDict(k=5)]
        for _ in range(N // 5):
            self.assertEqual(get_all(objs, "k"), [1, ("missing", "k"), 3, 4, 5])


if __name__ == "__main__":
    unittest.main()
