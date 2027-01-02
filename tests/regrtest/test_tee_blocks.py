"""itertools.tee shares its items through a chain of blocks."""
import copy
import gc
import itertools
import pickle
import unittest
import weakref


class Thing:
    alive = 0

    def __init__(self, value=0):
        self.value = value
        Thing.alive += 1

    def __del__(self):
        Thing.alive -= 1


class TeeTest(unittest.TestCase):
    def test_items_in_every_order(self):
        for size in (0, 1, 2, 56, 57, 58, 113, 114, 115, 500):
            source = list(range(size))
            a, b = itertools.tee(source)
            self.assertEqual(list(a), source)
            self.assertEqual(list(b), source)
            a, b = itertools.tee(iter(source))
            self.assertEqual([p for p in zip(a, b)], list(zip(source, source)))
            a, b, c = itertools.tee((x for x in source), 3)
            self.assertEqual(list(itertools.islice(b, 60)), source[:60])
            self.assertEqual(list(a), source)
            self.assertEqual(list(b), source[60:])
            self.assertEqual(sum(c), sum(source))

    def test_passed_items_are_freed(self):
        gc.collect()
        before = Thing.alive
        a, b = itertools.tee(Thing(i) for i in range(5000))
        most = 0
        for x, y in zip(a, b):
            self.assertIs(x, y)
            most = max(most, Thing.alive - before)
        del x, y
        self.assertLess(most, 200)
        del a, b
        gc.collect()
        self.assertEqual(Thing.alive, before)

    def test_one_branch_dropped(self):
        before = Thing.alive
        a, b = itertools.tee(Thing(i) for i in range(5000))
        next(b)
        del b
        most = 0
        for x in a:
            most = max(most, Thing.alive - before)
        del x
        self.assertLess(most, 200)

    def test_a_long_chain_of_blocks_is_dropped(self):
        a, b = itertools.tee(range(400000))
        for x in a:
            pass
        self.assertEqual(next(b), 0)
        del a, b

    def test_backwards_reads(self):
        branches = list(itertools.tee(range(300), 50))
        while branches:
            branch = branches.pop()
            self.assertEqual(next(branch), 0)
            self.assertEqual(sum(branch), sum(range(300)))

    def test_copies(self):
        a, = itertools.tee("abcdef", 1)
        self.assertEqual(next(a), "a")
        b = copy.copy(a)
        self.assertIsNot(a, b)
        self.assertIs(type(a), type(b))
        self.assertEqual(next(a), "b")
        self.assertEqual("".join(b), "bcdef")
        self.assertEqual("".join(a), "cdef")
        c = a.__copy__()
        self.assertEqual(list(c), [])

    def test_tee_of_a_branch(self):
        a, b = itertools.tee(iter("abcdef"))
        next(a)
        c, d = itertools.tee(a)
        self.assertEqual("".join(c), "bcdef")
        self.assertEqual("".join(d), "bcdef")
        self.assertEqual("".join(b), "abcdef")
        self.assertIsNot(a, c)
        e = type(a)("xyz")
        self.assertEqual(list(e), ["x", "y", "z"])

    def test_counts(self):
        self.assertEqual(itertools.tee("ab", 0), ())
        self.assertEqual(len(itertools.tee("ab", 1)), 1)
        self.assertEqual(len(itertools.tee("ab", 70)), 70)
        self.assertEqual(len(itertools.tee("ab", True)), 1)
        self.assertRaises(ValueError, itertools.tee, "ab", -1)
        self.assertRaises(TypeError, itertools.tee, "ab", "a")
        self.assertRaises(TypeError, itertools.tee, "ab", None)
        self.assertRaises(TypeError, itertools.tee, 5, 1)
        self.assertRaises(TypeError, itertools.tee)
        self.assertRaises(TypeError, itertools.tee, "ab", 1, 2)

    def test_the_class(self):
        cls = type(itertools.tee("")[0])
        self.assertEqual(cls.__name__, "_tee")
        self.assertRaises(TypeError, type, "Sub", (cls,), {})
        self.assertRaises(TypeError, cls)
        self.assertRaises(TypeError, cls, 5)
        a, b = itertools.tee([1])
        self.assertIs(iter(a), a)
        for protocol in range(pickle.HIGHEST_PROTOCOL + 1):
            self.assertRaises(TypeError, pickle.dumps, a, protocol)
        self.assertRaises(TypeError, copy.deepcopy, a)

    def test_an_error_in_the_source(self):
        def source():
            yield 1
            raise KeyError("x")
        a, b = itertools.tee(source())
        self.assertEqual(next(a), 1)
        self.assertRaises(KeyError, next, a)
        self.assertRaises(StopIteration, next, a)
        self.assertEqual(list(b), [1])

    def test_a_source_that_goes_on_after_its_end(self):
        class Source:
            def __init__(self):
                self.steps = [1, StopIteration, 2, StopIteration]

            def __iter__(self):
                return self

            def __next__(self):
                step = self.steps.pop(0) if self.steps else StopIteration
                if step is StopIteration:
                    raise StopIteration
                return step
        a, b = itertools.tee(Source())
        self.assertEqual(list(a), [1])
        self.assertEqual(list(b), [1, 2])
        self.assertEqual(list(a), [2])

    def test_a_source_that_reads_the_branch(self):
        class Source:
            def __iter__(self):
                return self

            def __next__(self):
                return next(branches[1])
        branches = itertools.tee(Source())
        with self.assertRaisesRegex(RuntimeError, "tee"):
            next(branches[0])

    def test_weak_references(self):
        a, b = itertools.tee(range(10))
        ref = weakref.ref(a)
        self.assertIs(ref(), a)
        proxy = weakref.proxy(b)
        self.assertEqual(next(proxy), 0)
        del a, b
        gc.collect()
        self.assertIsNone(ref())

    def test_cycles_are_collected(self):
        gc.collect()
        before = Thing.alive
        for _ in range(20):
            thing = Thing()
            a, b = itertools.tee([thing, thing])
            thing.tee = a
            next(b)
            del thing, a, b
        gc.collect()
        self.assertEqual(Thing.alive, before)
        for _ in range(20):
            thing = Thing()
            thing.tee = itertools.tee(iter([thing] * 200))
            for x in thing.tee[0]:
                pass
            del thing, x
        gc.collect()
        self.assertEqual(Thing.alive, before)

    def test_inside_other_adapters(self):
        def pairs(items):
            a, b = itertools.tee(items)
            next(b, None)
            return zip(a, b)
        for _ in range(50):
            self.assertEqual(list(pairs(range(100))),
                             [(i, i + 1) for i in range(99)])
            total = 0
            for (x, y), z in zip(pairs(range(130)), itertools.count()):
                total += (y - x) * z
            self.assertEqual(total, sum(range(129)))


if __name__ == "__main__":
    unittest.main()
