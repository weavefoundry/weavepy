"""`x, = s` of a one-item set or frozenset from compiled code.

A set or frozenset holding exactly one item unpacks to that item in place;
every other size raises as CPython does. Each case runs hot, from a
temporary (a set comprehension, as `posixpath.commonpath` writes it) and
from a local, and must agree with CPython, including a heap item that
outlives its set and the set left unchanged.
"""

import os.path
import unittest

N = 3000


class Item:
    pass


class UnpackOneItemSetTests(unittest.TestCase):
    def test_temporaries_and_locals(self):
        paths = ("/a/b", "/a/c")
        fs = frozenset([Item()])
        s = {"only"}

        def run():
            out = None
            for i in range(N):
                isabs, = {p.startswith("/") for p in paths}
                (x,) = s
                (y,) = fs
                (z,) = {i}
                (w,) = frozenset({(i, "k")})
                out = (isabs, x, type(y).__name__, z, w)
            return out

        self.assertEqual(run(), (True, "only", "Item", N - 1, (N - 1, "k")))
        self.assertEqual(s, {"only"})

    def test_heap_item_outlives_set(self):
        def run():
            got = None
            for i in range(N):
                (got,) = {Item()}
            return got

        self.assertIsInstance(run(), Item)

    def test_wrong_sizes(self):
        def run():
            errs = []
            for i in range(N):
                for v in (set(), {1, 2}, frozenset(), frozenset({1, 2, 3})):
                    try:
                        (a,) = v
                    except ValueError as e:
                        errs.append(str(e))
            return errs[-4:], len(errs)

        msgs, n = run()
        self.assertEqual(n, 4 * N)
        self.assertEqual(
            msgs,
            [
                "not enough values to unpack (expected 1, got 0)",
                "too many values to unpack (expected 1)",
                "not enough values to unpack (expected 1, got 0)",
                "too many values to unpack (expected 1)",
            ],
        )

    def test_commonpath(self):
        def run():
            out = None
            for i in range(N):
                out = (
                    os.path.commonpath(["/a/b/c", "/a/b/d"]),
                    os.path.commonpath(["a/b", "a/c"]),
                )
            return out

        self.assertEqual(run(), (os.path.normpath("/a/b"), "a"))
        with self.assertRaises(ValueError):
            os.path.commonpath(["/a", "b"])


if __name__ == "__main__":
    unittest.main()
