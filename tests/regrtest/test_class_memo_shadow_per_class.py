"""Class values read through instances of classes that come and go.

A compiled read site remembers a class's value and what proves that an
instance of that class doesn't hold the name itself. The proof belongs to
the class it was made for: a later class whose shared attribute names
land at the address of a dead class's must not inherit it. Each case runs
hot and must agree with CPython: instances that shadow the name as their
first attribute, in classes made and dropped one after another, and a
`configparser` instance whose `optionxform` is its own.
"""

import configparser
import gc
import unittest

N = 300


def read(o):
    return o.tag


class ClassMemoShadowPerClassTests(unittest.TestCase):
    def test_fresh_classes_shadowing_first(self):
        def run():
            out = []
            for i in range(N):
                class A:
                    tag = "class"

                plain = A()
                plain.x = 1
                first = read(plain)
                bare = A()
                second = read(bare)
                own = A()
                own.tag = "own"
                out.append((first, second, read(own), read(bare)))
                del A, plain, bare, own
                gc.collect()
            return out

        got = run()
        self.assertEqual(set(got), {("class", "class", "own", "class")})

    def test_alternating_orders(self):
        def run():
            seen = set()
            for i in range(N):
                class B:
                    tag = "class"

                a = B()
                if i % 2:
                    a.tag = "own"
                    a.x = 1
                else:
                    a.x = 1
                for _ in range(3):
                    seen.add((i % 2, read(a)))
                del B, a
                if i % 7 == 0:
                    gc.collect()
            return sorted(seen)

        self.assertEqual(run(), [(0, "class"), (1, "own")])

    def test_configparser_own_optionxform(self):
        def run():
            out = None
            for i in range(N):
                warm = configparser.RawConfigParser()
                warm.add_section("s")
                warm.set("s", "k", "v")
                warm.get("s", "k")
                cf = configparser.RawConfigParser()
                cf.add_section("non-string")
                cf.optionxform = lambda x: x
                cf.set("non-string", 1, 1)
                out = (warm.get("s", "K"), cf.get("non-string", 1))
            return out

        self.assertEqual(run(), ("v", 1))


if __name__ == "__main__":
    unittest.main()
