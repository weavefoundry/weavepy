"""OrderedDict key, value and item iterators stepped by itertools.chain,
zip, map, enumerate, list and next in hot loops (inspect.Signature._bind
chains one): mutation errors, keys with their own __eq__, values lost
from the underlying dict, and partly consumed iterators."""

import collections
import itertools
import unittest

N = 300


class Key:
    def __init__(self, k):
        self.k = k

    def __hash__(self):
        return hash(self.k)

    def __eq__(self, other):
        return isinstance(other, Key) and other.k == self.k


class AdapterTest(unittest.TestCase):
    def test_chain_partly_consumed(self):
        od = collections.OrderedDict(a=1, b=2, c=3, d=4)
        for _ in range(N):
            it = iter(od.values())
            self.assertEqual(next(it), 1)
            self.assertEqual(list(itertools.chain((), it)), [2, 3, 4])
            self.assertEqual(list(it), [])
            kt = iter(od.keys())
            next(kt)
            self.assertEqual(list(itertools.chain(("z",), kt)), ["z", "b", "c", "d"])
            items = iter(od.items())
            self.assertEqual(list(itertools.chain(items, [("e", 5)]))[-2:], [("d", 4), ("e", 5)])

    def test_zip_map_enumerate(self):
        od = collections.OrderedDict((i, str(i)) for i in range(5))
        for _ in range(N):
            self.assertEqual(list(zip(od.values(), od.keys())), [(str(i), i) for i in range(5)])
            self.assertEqual(list(map(len, od.values())), [1] * 5)
            self.assertEqual(list(enumerate(od.values()))[-1], (4, "4"))
            self.assertEqual(sum(od.keys()), 10)

    def test_reordered_and_mutated(self):
        for _ in range(N // 3):
            od = collections.OrderedDict(a=1, b=2, c=3)
            od.move_to_end("a")
            self.assertEqual(list(itertools.chain(od.values())), [2, 3, 1])
            it = iter(od.values())
            next(it)
            od["z"] = 9
            with self.assertRaises(RuntimeError):
                list(itertools.chain(it))
            it = iter(od.items())
            next(it)
            od.move_to_end("b")
            with self.assertRaises(RuntimeError):
                list(zip(it, range(9)))

    def test_custom_keys(self):
        od = collections.OrderedDict((Key(i), i) for i in range(3))
        for _ in range(N // 3):
            self.assertEqual(list(itertools.chain(od.values())), [0, 1, 2])
            self.assertEqual([k.k for k in itertools.chain(od.keys())], [0, 1, 2])

    def test_value_lost_from_payload(self):
        for _ in range(N // 3):
            od = collections.OrderedDict(a=1, b=2)
            it = iter(od.values())
            dict.__delitem__(od, "b")
            with self.assertRaises(RuntimeError):
                next(it)
            od = collections.OrderedDict(a=1, b=2)
            it = iter(od.values())
            dict.__delitem__(od, "b")
            dict.__setitem__(od, "x", 0)
            self.assertEqual(list(itertools.chain(itertools.islice(it, 1))), [1])
            with self.assertRaises(KeyError):
                list(itertools.chain(it))

    def test_key_without_node(self):
        for _ in range(N // 3):
            od = collections.OrderedDict(a=1, b=2)
            dict.__setitem__(od, "x", 0)
            self.assertEqual(list(itertools.chain(od.values())), [1, 2])
            self.assertEqual(list(od.items()), [("a", 1), ("b", 2)])
            it = iter(od.keys())
            dict.__setitem__(od, "y", 0)
            with self.assertRaises(RuntimeError):
                next(it)

    def test_subclass_and_signature(self):
        import inspect

        def f(a, b=1, *c, d=2, **e):
            pass

        params = inspect.signature(f).parameters
        for _ in range(N):
            it = iter(params.values())
            next(it)
            self.assertEqual([p.name for p in itertools.chain((), it)], ["b", "c", "d", "e"])


if __name__ == "__main__":
    unittest.main()
