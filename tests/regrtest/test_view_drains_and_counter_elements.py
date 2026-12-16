"""list() and sum() of one-dimensional memoryviews, Counter.elements()
and chain.from_iterable(starmap(repeat, ...)) drained at once, items-view
comparisons, and int.bit_count() of big ints."""

import array
import collections
import itertools
import unittest


class MemoryviewDrainTests(unittest.TestCase):
    def test_cast_list_and_sum(self):
        data = array.array("i", range(-50, 250)).tobytes()
        mv = memoryview(data).cast("i")
        self.assertEqual(list(mv), list(range(-50, 250)))
        self.assertEqual(sum(mv), sum(range(-50, 250)))
        self.assertEqual(sum(mv, 10), sum(range(-50, 250)) + 10)
        self.assertEqual(tuple(mv[::-3]), tuple(range(-50, 250))[::-3])
        self.assertEqual(list(mv[10:20:2]), list(range(-40, -30, 2)))

    def test_formats(self):
        d = array.array("d", [0.5, 1.5, -2.25]).tobytes()
        self.assertEqual(list(memoryview(d).cast("d")), [0.5, 1.5, -2.25])
        self.assertEqual(sum(memoryview(d).cast("d")), -0.25)
        b = bytes(range(10))
        self.assertEqual(list(memoryview(b)), list(range(10)))
        self.assertEqual(sum(memoryview(b)), 45)
        self.assertEqual(list(memoryview(b).cast("c")), [bytes([i]) for i in range(10)])
        with self.assertRaises(TypeError):
            sum(memoryview(b).cast("c"))
        self.assertEqual(list(memoryview(b).cast("?")), [False] + [True] * 9)
        self.assertEqual(sum(memoryview(b).cast("?")), 9)
        q = array.array("Q", [2 ** 64 - 1, 1]).tobytes()
        self.assertEqual(sum(memoryview(q).cast("Q")), 2 ** 64)

    def test_bytearray_and_errors(self):
        ba = bytearray(b"\x01\x02\x03")
        mv = memoryview(ba)
        self.assertEqual(list(mv), [1, 2, 3])
        ba[0] = 9
        self.assertEqual(sum(mv), 14)
        mv.release()
        with self.assertRaises(ValueError):
            list(mv)
        with self.assertRaises(ValueError):
            sum(mv)
        m2 = memoryview(bytes(8)).cast("B", (2, 4))
        with self.assertRaises(NotImplementedError):
            list(m2)
        with self.assertRaises(TypeError):
            list(memoryview(bytes(4)).cast("i", ()))


class ElementsTests(unittest.TestCase):
    def test_counter_elements(self):
        c = collections.Counter("abracadabra")
        self.assertEqual(list(c.elements()), list("aaaaabbrrcd"))
        c["z"] = -2
        c["y"] = 0
        self.assertEqual(sorted(c.elements()), sorted("abracadabra"))
        it = c.elements()
        self.assertEqual(next(it), "a")
        self.assertEqual("".join(it), "aaaabbrrcd")
        self.assertEqual(list(it), [])
        with self.assertRaises(TypeError):
            list(collections.Counter({"x": 1.5}).elements())

    def test_chain_starmap_repeat(self):
        chain, starmap, repeat = itertools.chain, itertools.starmap, itertools.repeat
        pairs = [("a", 2), ("b", 3), ("c", -1)]
        self.assertEqual(list(chain.from_iterable(starmap(repeat, pairs))), list("aabbb"))
        self.assertEqual(list(chain.from_iterable(starmap(repeat, tuple(pairs)))), list("aabbb"))
        self.assertEqual(list(chain.from_iterable(starmap(repeat, dict(pairs).items()))), list("aabbb"))
        self.assertEqual(list(chain.from_iterable(starmap(repeat, [("t", True)]))), ["t"])
        sm = starmap(repeat, [("q", 2), ("r", 1)])
        ch = chain.from_iterable(sm)
        self.assertEqual(list(ch), ["q", "q", "r"])
        self.assertEqual(list(sm), [])

        class R(repeat):
            pass

        self.assertEqual(list(chain.from_iterable(starmap(R, [("r", 2)]))), ["r", "r"])
        d = {"x": 1, "y": 2}
        items = iter(d.items())
        ch = chain.from_iterable(starmap(repeat, items))
        self.assertEqual(list(ch), ["x", "y", "y"])
        self.assertEqual(list(items), [])

    def test_finalizer_order(self):
        log = []

        class K:
            def __del__(self):
                log.append("del")

        c = collections.Counter({K(): 2})
        e = c.elements()
        del c
        self.assertEqual(len(list(e)), 2)
        del e
        self.assertEqual(log, ["del"])


class ItemsViewTests(unittest.TestCase):
    def test_comparisons(self):
        a = {i: str(i) for i in range(50)}
        b = dict(a)
        self.assertTrue(a.items() == b.items())
        self.assertTrue(a.items() <= b.items())
        self.assertFalse(a.items() < b.items())
        b[50] = "x"
        self.assertTrue(a.items() < b.items())
        self.assertTrue(b.items() >= a.items())
        b[3] = "y"
        self.assertFalse(a.items() <= b.items())
        self.assertTrue({1: 1}.items() == {1: 1.0}.items())
        self.assertTrue({1: True}.items() == {1: 1}.items())
        self.assertTrue({1.0: 1}.items() == {1: 1}.items())
        self.assertTrue({(1, 2): None}.items() == {(1, 2): None}.items())
        self.assertFalse({"k": None}.items() == {"k": 0}.items())
        self.assertTrue({}.items() <= {1: 2}.items())

    def test_nan_and_custom_eq(self):
        n1, n2 = float("nan"), float("nan")
        self.assertTrue({1: n1}.items() == {1: n1}.items())
        self.assertFalse({1: n1}.items() == {1: n2}.items())
        calls = []

        class E:
            def __eq__(self, other):
                calls.append(1)
                return True

            __hash__ = object.__hash__

        self.assertTrue({1: E()}.items() == {1: E()}.items())
        self.assertEqual(calls, [1])

    def test_subclasses(self):
        a = {i: i for i in range(10)}
        od = collections.OrderedDict(a)
        self.assertTrue(od.items() == a.items())
        self.assertTrue(collections.Counter(a).items() <= a.items())


class BitCountTests(unittest.TestCase):
    def test_big(self):
        for x in (2 ** 64 - 1, 2 ** 64, -(2 ** 100) - 1, (1 << 1000) - 1, -(3 ** 200)):
            with self.subTest(x=x):
                self.assertEqual(x.bit_count(), bin(x).count("1"))
                self.assertEqual(x.bit_length(), len(bin(abs(x))) - 2)

        class I(int):
            pass

        self.assertEqual(I(2 ** 70 + 3).bit_count(), 3)
        self.assertEqual(True.bit_count(), 1)


if __name__ == "__main__":
    unittest.main()
