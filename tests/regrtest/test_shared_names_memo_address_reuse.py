"""A name looked up among a class's shared attribute names, class after class.

A class summarizes its instances' attribute names by a few bits of their
hashes, and a search of the names that may hold one is remembered for the
reading site, so that the next instance over the same names answers
without a search. What is remembered belongs to those names alone: a class
made and dropped in a loop leaves the address of its names to a later
class's, which holds names of its own. Each case picks a second name whose
hash shares the first's summary bit under any hash seed, runs hot, and
must agree with CPython.
"""

import gc
import unittest

N = 200


def sharing_a_bit(name):
    return next(
        n
        for n in ("x%d" % i for i in range(4000))
        if (hash(n) ^ hash(name)) & 63 == 0
    )


class SharedNamesMemoAddressReuseTests(unittest.TestCase):
    def test_class_value_then_own_value(self):
        other = sharing_a_bit("tag")

        def read(o):
            return o.tag

        def run():
            out = set()
            for i in range(N):
                class A:
                    tag = "class"

                first = read(A())
                plain = A()
                setattr(plain, other, 1)
                second = read(plain)
                del A, plain
                gc.collect()
                # (Several, so that one of their names takes the dead
                # class's address whatever else was allocated since.)
                keep = []
                for k in range(8):
                    class B:
                        tag = "class"

                    third = read(B())
                    own = B()
                    own.tag = "own"
                    out.add((first, second, third, read(own)))
                    keep.append(own)
                del B, own, keep
                gc.collect()
            return out

        self.assertEqual(run(), {("class", "class", "class", "own")})

    def test_method_then_own_callable(self):
        other = sharing_a_bit("act")

        def call(o):
            return o.act()

        def run():
            out = set()
            for i in range(N):
                class A:
                    def act(self):
                        return "method"

                first = call(A())
                plain = A()
                setattr(plain, other, 1)
                second = call(plain)
                del A, plain
                gc.collect()
                keep = []
                for k in range(8):
                    class B:
                        def act(self):
                            return "method"

                    third = call(B())
                    own = B()
                    own.act = lambda: "own"
                    out.add((first, second, third, call(own)))
                    keep.append(own)
                del B, own, keep
                gc.collect()
            return out

        self.assertEqual(run(), {("method", "method", "method", "own")})

    def test_hasattr_and_getattr_default(self):
        other = sharing_a_bit("flag")

        def probe(o):
            return hasattr(o, "flag"), getattr(o, "flag", None)

        def run():
            out = set()
            for i in range(N):
                class A:
                    pass

                first = probe(A())
                plain = A()
                setattr(plain, other, 1)
                second = probe(plain)
                del A, plain
                gc.collect()
                keep = []
                for k in range(8):
                    class B:
                        pass

                    third = probe(B())
                    own = B()
                    own.flag = 7
                    out.add((first, second, third, probe(own)))
                    keep.append(own)
                del B, own, keep
                gc.collect()
            return out

        miss = (False, None)
        self.assertEqual(run(), {(miss, miss, miss, (True, 7))})

    def test_names_after_a_deletion(self):
        # An instance that deletes a leading attribute keeps the rest over
        # names of its own, which close up: what a site remembered of them
        # before the deletion says nothing of them after it.
        def read(o):
            return o.b

        class C:
            b = "class"

        def run():
            out = set()
            for i in range(N):
                objs = []
                # (Distinct deletions, so that the last instances' names
                # are their own and not shared with the others'.)
                for k in range(12):
                    o = C()
                    for j in range(14):
                        setattr(o, "f%d" % j, j)
                    delattr(o, "f%d" % k)
                    o.a = 1
                    o.b = "own"
                    out.add(read(o))
                    del o.f13
                    out.add(read(o))
                    del o.a
                    out.add(read(o))
                    objs.append(o)
                out.add(read(C()))
            return out

        self.assertEqual(run(), {"own", "class"})


if __name__ == "__main__":
    unittest.main()
