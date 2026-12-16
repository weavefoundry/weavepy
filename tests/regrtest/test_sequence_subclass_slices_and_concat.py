"""Slices of list, str and tuple subclasses, and str + a str subclass.

A subclass that keeps its base's __getitem__ slices as its payload does,
answering the base type; one that overrides it runs its own code, also
after a patch mid-loop. An exact str plus a str subclass's instance
concatenates the payloads unless the subclass defines __radd__.
"""

import unittest

N = 600


class L(list):
    pass


class S(str):
    pass


class T(tuple):
    pass


class SequenceSubclassSlices(unittest.TestCase):
    def test_kept_getitem(self):
        l, s, t = L([1, 2, 3, 4]), S("abcd"), T((1, 2, 3, 4))
        for _ in range(N):
            self.assertEqual(type(l[1:]), list)
            self.assertEqual(l[1:3], [2, 3])
            self.assertEqual(l[::-2], [4, 2])
            self.assertEqual(type(s[1:]), str)
            self.assertEqual(s[:-1], "abc")
            self.assertEqual(type(t[1:]), tuple)
            self.assertEqual(t[-2:], (3, 4))
        r = l[:]
        r.append(9)
        self.assertEqual(l, [1, 2, 3, 4])

    def test_own_getitem(self):
        class G(list):
            def __getitem__(self, k):
                return ("own", k)

        g = G([1, 2, 3])
        for _ in range(N):
            self.assertEqual(g[1:], ("own", slice(1, None, None)))

    def test_patched_mid_loop(self):
        class P(str):
            pass

        p = P("hello")
        out = []
        for i in range(N):
            if i == N // 2:
                P.__getitem__ = lambda self, k: "patched"
            out.append(p[1:3])
        self.assertEqual(out[N // 2 - 1], "el")
        self.assertEqual(out[N // 2], "patched")
        self.assertEqual(out[-1], "patched")

    def test_bad_bounds(self):
        l = L([1, 2])
        for _ in range(N):
            with self.assertRaises(TypeError):
                l["a":]
            with self.assertRaises(ValueError):
                l[::0]


class StrSubclassConcat(unittest.TestCase):
    def test_kept_add(self):
        s = S("ab")
        for _ in range(N):
            r = s.upper() + s
            self.assertEqual(type(r), str)
            self.assertEqual(r, "ABab")
            self.assertEqual(type(s + "x"), str)
            self.assertEqual("x" + s, "xab")
            acc = "z"
            acc += s
            self.assertEqual(acc, "zab")
            self.assertEqual(type(acc), str)

    def test_radd(self):
        class R(str):
            def __radd__(self, other):
                return "radd"

        r = R("q")
        for _ in range(N):
            self.assertEqual("x" + r, "radd")
            self.assertEqual(type(r + "x"), str)

    def test_add_override(self):
        class A(str):
            def __add__(self, other):
                return "own"

        a = A("q")
        for _ in range(N):
            self.assertEqual(a + "x", "own")
            self.assertEqual("x" + a, "xq")

    def test_mismatch(self):
        s = S("ab")
        for _ in range(N):
            with self.assertRaises(TypeError):
                1 + s
            with self.assertRaises(TypeError):
                "x" - s


if __name__ == "__main__":
    unittest.main()
