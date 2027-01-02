"""A dict subclass with `__missing__` used as globals, then kept alive only
by a reference cycle through its own values.

Builtin lookups elsewhere ask whether such globals may serve them. Once no
code runs with the owner's dict, the answer must go back to the fast
paths, even while the cycle keeps the owner alive, and a function still
running with the dict must keep its misses going to `__missing__`. A pure
`__hash__` evaluated meanwhile must keep working (`typing.NamedTuple`
evaluates its annotations under such globals).
"""

import dataclasses
import gc
import typing
import unittest
import weakref


class Fallback(dict):
    def __missing__(self, key):
        if key == "magic":
            return 42
        raise KeyError(key)


@dataclasses.dataclass(frozen=True)
class Before:
    a: int
    b: int = 0


class Later(typing.NamedTuple):
    x: int
    y: "Undefined" = 0  # noqa: F821


class GlobalsMissingCycle(unittest.TestCase):
    def test_cyclic_owner_released(self):
        g = Fallback()
        g["me"] = g
        r = weakref.ref(g)
        exec("def f():\n    return magic + len('ab')\n", g)
        # (Out of the dict, as `annotationlib` drops its function: a
        # function stored in its own globals is a cycle through the dict.)
        f = g.pop("f")
        for _ in range(3000):
            self.assertEqual(f(), 44)
        del g
        for _ in range(3000):
            self.assertEqual(f(), 44)
        del f
        total = 0
        for i in range(3000):
            total += abs(-i) + len("xy")
        self.assertEqual(total, sum(range(3000)) + 6000)
        gc.collect()
        self.assertIsNone(r())

    def test_running_code_keeps_missing(self):
        g = Fallback()
        g["me"] = g
        exec(
            "def run(n):\n"
            "    t = 0\n"
            "    for i in range(n):\n"
            "        t += magic + len('a')\n"
            "    return t\n",
            g,
        )
        run = g["run"]
        del g
        self.assertEqual(run(5000), 5000 * 43)

    def test_leaf_hash_after_namedtuple(self):
        for i in range(5000):
            d = {Before(i % 7): i}
            self.assertEqual(d[Before(i % 7)], i)
            self.assertEqual(hash(Before(i)), hash((i, 0)))
        self.assertEqual(Later(1), (1, 0))


if __name__ == "__main__":
    unittest.main()
