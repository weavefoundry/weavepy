"""Constructor calls of classes whose `__init__` only stores its parameters,
in loops that also compare the new instances.

Tier 2 compiles such loops and builds the instances with their fields in
place, with no `__init__` frame. The instances must hold the same values
and dicts as ones `__init__` built, their arguments' references must be
counted, and a change to the class or its `__init__` must take effect.
"""

import dataclasses
import sys
import unittest


@dataclasses.dataclass
class DC:
    a: int
    b: str = "x"


class P:
    def __init__(self, a, b="x"):
        self.a = a
        self.b = b

    def __eq__(self, o):
        if o.__class__ is self.__class__:
            return (self.a, self.b) == (o.a, o.b)
        return NotImplemented


class ConstructorThenCompare(unittest.TestCase):
    def test_dataclass(self):
        ref = DC(7, "y")
        hits = 0
        for i in range(5000):
            if DC(i) == ref:
                hits += 1
            if DC(i, "y") == ref:
                hits += 10
        self.assertEqual(hits, 10)
        d = DC(3)
        self.assertEqual(vars(d), {"a": 3, "b": "x"})

    def test_plain_class(self):
        ref = P(9, "z")
        out = []
        for i in range(5000):
            if P(i, "z") == ref:
                out.append(i)
            P(i) == ref
        self.assertEqual(out, [9])

    def test_kept_instances(self):
        ref = P(-1)
        kept = []
        for i in range(3000):
            p = P(i)
            if p == ref:
                break
            kept.append(p)
        self.assertEqual(len(kept), 3000)
        self.assertEqual([k.a for k in kept[:3]], [0, 1, 2])
        self.assertEqual({k.b for k in kept}, {"x"})
        self.assertEqual(vars(kept[-1]), {"a": 2999, "b": "x"})

    def test_argument_references(self):
        item = ["payload"]
        base = sys.getrefcount(item)
        ref = P(None)
        kept = []
        for i in range(3000):
            p = P(item)
            if p == ref:
                break
            if i % 1000 == 0:
                kept.append(p)
        del p
        self.assertEqual(sys.getrefcount(item), base + len(kept))
        kept.clear()
        self.assertEqual(sys.getrefcount(item), base)

    def test_init_replaced_mid_loop(self):
        class Q:
            def __init__(self, a):
                self.a = a

            def __eq__(self, o):
                return self.a == o.a

        def init2(self, a):
            self.a = a * 2

        ref = Q(4010)
        seen = []
        for i in range(4000):
            if i == 2000:
                Q.__init__ = init2
            if Q(i) == ref:
                seen.append(i)
        self.assertEqual(seen, [2005])

    def test_class_rebound_mid_loop(self):
        class R:
            def __init__(self, a):
                self.a = a

            def __eq__(self, o):
                return self.a == o.a

        class S(R):
            def __init__(self, a):
                self.a = -a

        g = {"K": R, "S": S, "ref": R(-2007)}
        exec(
            "def run():\n"
            "    seen = []\n"
            "    for i in range(4000):\n"
            "        if i == 2000:\n"
            "            globals()['K'] = globals()['S']\n"
            "        if K(i) == ref:\n"
            "            seen.append(i)\n"
            "    return seen\n",
            g,
        )
        self.assertEqual(g["run"](), [2007])

    def test_raising_compare_after_build(self):
        class E:
            def __init__(self, a):
                self.a = a

            def __eq__(self, o):
                if self.a == 2500:
                    raise ValueError(self.a)
                return False

        ref = E(0)
        with self.assertRaises(ValueError) as cm:
            for i in range(1, 4000):
                E(i) == ref
        self.assertEqual(cm.exception.args, (2500,))


if __name__ == "__main__":
    unittest.main()
