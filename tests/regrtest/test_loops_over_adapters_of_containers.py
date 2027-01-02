"""Loops over zip, enumerate, map, filter, and reversed of any container.

What the loop gets, where it ends, and what is left of a shared iterator
have to be the same whether the container is a list or anything else that
can be iterated, also once the loop runs often.
"""

import array
import collections
import unittest

ROUNDS = 400


def zipped(a, b):
    out = []
    for pair in zip(a, b):
        out.append(pair)
    return out


def numbered(a):
    out = []
    for i, x in enumerate(a):
        out.append((i, x))
    return out


def mapped(f, a):
    out = []
    for x in map(f, a):
        out.append(x)
    return out


def filtered(f, a):
    out = []
    for x in filter(f, a):
        out.append(x)
    return out


def backward(a):
    out = []
    for x in reversed(a):
        out.append(x)
    return out


def containers():
    yield [1, 0, 2]
    yield (1, 0, 2)
    yield collections.deque([1, 0, 2])
    yield array.array("i", [1, 0, 2])
    yield {1: "a", 0: "b", 2: "c"}
    yield {1: "a", 0: "b", 2: "c"}.keys()
    yield collections.OrderedDict([(1, "a"), (0, "b"), (2, "c")])
    yield collections.defaultdict(list, {1: [], 0: [], 2: []})
    yield collections.Counter({1: 5, 0: 4, 2: 3})
    yield bytes([1, 0, 2])
    yield bytearray([1, 0, 2])


class Loud:
    log = []

    def __init__(self, name):
        self.name = name

    def __del__(self):
        Loud.log.append(self.name)


class LoopTests(unittest.TestCase):
    def test_every_container(self):
        want = [1, 0, 2]
        for _ in range(ROUNDS // 10):
            for box in containers():
                with self.subTest(kind=type(box).__name__):
                    self.assertEqual(zipped(box, box), [(x, x) for x in want])
                    self.assertEqual(zipped(box, "ab"), [(1, "a"), (0, "b")])
                    self.assertEqual(numbered(box), list(enumerate(want)))
                    self.assertEqual(mapped(str, box), ["1", "0", "2"])
                    self.assertEqual(mapped(type, box), [int] * 3)
                    self.assertEqual(filtered(None, box), [1, 2])
                    self.assertEqual(list(map(str, box)), ["1", "0", "2"])
                    self.assertEqual(list(filter(None, box)), [1, 2])
                    self.assertEqual(backward(box), [2, 0, 1])

    def test_empty_containers(self):
        empties = [[], (), {}, set(), "", b"", collections.deque(),
                   array.array("d"), collections.OrderedDict(),
                   collections.Counter()]
        for _ in range(ROUNDS // 10):
            for box in empties:
                self.assertEqual(zipped(box, [1]), [])
                self.assertEqual(numbered(box), [])
                self.assertEqual(mapped(str, box), [])
                self.assertEqual(filtered(None, box), [])

    def test_a_shared_iterator_keeps_what_is_left(self):
        def first_two(source):
            out = []
            for pair in zip(source, "ab"):
                out.append(pair[0])
            return out

        for _ in range(ROUNDS):
            # (zip takes an item from its first source before it finds the
            # second at its end.)
            it = iter(collections.deque(range(5)))
            self.assertEqual(first_two(it), [0, 1])
            self.assertEqual(list(it), [3, 4])
            it = iter(dict.fromkeys(range(5)))
            self.assertEqual(first_two(it), [0, 1])
            self.assertEqual(list(it), [3, 4])

    def test_an_ended_adapter_stays_ended(self):
        for _ in range(ROUNDS):
            xs = [1, 2]
            it = enumerate(xs)
            self.assertEqual([p for p in it], [(0, 1), (1, 2)])
            xs.append(3)
            self.assertEqual(list(it), [])
            d = collections.deque([1, 2])
            m = map(str, d)
            self.assertEqual([p for p in m], ["1", "2"])
            self.assertEqual(list(m), [])

    def test_changes_during_the_loop(self):
        def grow_list(xs):
            out = []
            for i, x in enumerate(xs):
                out.append(x)
                if i < 3:
                    xs.append(x + 10)
            return out

        def grow_deque(d):
            for _, x in enumerate(d):
                d.append(x)

        def grow_dict(d):
            for k, _ in zip(d, d.values()):
                d[k + 100] = None

        def grow_by_callback(xs):
            return list(map(lambda x: xs.append(x) if len(xs) < 5 else x, xs))

        for _ in range(ROUNDS):
            self.assertEqual(grow_list([1, 2]), [1, 2, 11, 12, 21])
            self.assertEqual(grow_by_callback([1, 2, 3]),
                             [None, None, 3, 1, 2])
            with self.assertRaises(RuntimeError):
                grow_deque(collections.deque([1, 2]))
            with self.assertRaises(RuntimeError):
                grow_dict({1: 2, 3: 4})

    def test_callbacks_that_empty_their_source(self):
        def drain(d):
            return list(map(d.pop, list(d)))

        def pop_while_reading(d):
            return list(map(d.pop, d))

        for _ in range(ROUNDS):
            self.assertEqual(drain({"a": 1, "b": 2}), [1, 2])
            with self.assertRaises(RuntimeError):
                pop_while_reading({"a": 1, "b": 2})
            xs = [3, 2, 1, 0]
            self.assertEqual(list(map(xs.pop, xs)), [0, 1])
            self.assertEqual(xs, [3, 2])

    def test_strict(self):
        def strict(a, b):
            n = 0
            for _ in zip(a, b, strict=True):
                n += 1
            return n

        for _ in range(ROUNDS):
            d = collections.deque([1, 2])
            self.assertEqual(strict(d, d), 2)
            with self.assertRaisesRegex(ValueError, "argument 2 is shorter"):
                strict(d, [1])
            with self.assertRaisesRegex(ValueError, "argument 2 is longer"):
                strict(d, [1, 2, 3])

    def test_a_container_that_dies_with_the_loop(self):
        def run():
            n = 0
            for x in map(id, collections.deque([Loud("a"), Loud("b")])):
                n += 1
            Loud.log.append("after")
            return n

        for _ in range(ROUNDS):
            Loud.log = []
            self.assertEqual(run(), 2)
            self.assertEqual(sorted(Loud.log[:-1]), ["a", "b"])
            self.assertEqual(Loud.log[-1], "after")


class ClassMethodCallbackTests(unittest.TestCase):
    def test_from_keys(self):
        class Mine(dict):
            pass

        a, b = {"x": 1, "y": 2}, {"z": 3}

        def union(maps):
            out = {}
            for keys in map(dict.fromkeys, maps):
                out |= keys
            return out

        for _ in range(ROUNDS):
            self.assertEqual(union([a, b]), {"x": None, "y": None, "z": None})
            self.assertEqual(list(union(reversed([a, b]))), ["z", "x", "y"])
            got = list(map(dict.fromkeys, [a, "pq", ()], [1, 2, 3]))
            self.assertEqual(got, [{"x": 1, "y": 1}, {"p": 2, "q": 2}, {}])
            made = list(map(Mine.fromkeys, [a]))
            self.assertIs(type(made[0]), Mine)
            self.assertEqual(list(map(bytes.fromhex, ["00ff", ""])),
                             [b"\x00\xff", b""])
            with self.assertRaises(TypeError):
                list(map(dict.fromkeys, [1]))
            with self.assertRaises(TypeError):
                list(map(dict.fromkeys, [[[]]]))

    def test_chain_map(self):
        cm = collections.ChainMap({"a": 1, "b": 2}, {"b": 3, "c": 4})
        for _ in range(ROUNDS):
            self.assertEqual(list(cm), ["b", "c", "a"])
            self.assertEqual(dict(cm), {"b": 2, "c": 4, "a": 1})
            self.assertEqual(len(cm), 3)
            self.assertTrue(cm == {"a": 1, "b": 2, "c": 4})
            self.assertFalse(cm == {"a": 1})


if __name__ == "__main__":
    unittest.main()
