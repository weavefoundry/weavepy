"""Objects hashed and compared by identity as set members, dict keys,
items of tuple keys, and needles of list and tuple scans.

A runtime may hash such an object by its address without looking up
``__hash__`` and compare it without calling ``__eq__``. These tests pin
what that must not change: a class's own ``__hash__`` and ``__eq__`` are
called as often and in the order CPython calls them, an ``__eq__`` on
either side of a scan is asked, methods added to a class later take
effect, and unhashable items raise where they stand.
"""

import unittest

N = 3000


class Node:
    def __init__(self, v):
        self.v = v


class Slotted:
    __slots__ = ("v",)

    def __init__(self, v):
        self.v = v


class Keyed:
    hashes = 0
    eqs = 0

    def __init__(self, v):
        self.v = v

    def __hash__(self):
        Keyed.hashes += 1
        return hash(self.v)

    def __eq__(self, other):
        Keyed.eqs += 1
        return isinstance(other, Keyed) and self.v == other.v


class EqOnly:
    """Identity hash, an equality of its own."""

    asked = 0
    __hash__ = object.__hash__

    def __init__(self, v):
        self.v = v

    def __eq__(self, other):
        EqOnly.asked += 1
        return isinstance(other, EqOnly) and self.v == other.v


class Unhashable:
    def __eq__(self, other):
        return self is other


class Num(int):
    pass


class Sets(unittest.TestCase):
    def test_add_and_membership(self):
        nodes = [Node(i) for i in range(6)] + [Slotted(i) for i in range(6)]
        for i in range(N):
            s = set()
            for x in nodes:
                s.add(x)
                s.add(x)
            self.assertEqual(len(s), 12)
            for x in nodes:
                self.assertIn(x, s)
            self.assertNotIn(Node(0), s)
            s.discard(nodes[0])
            s.discard(nodes[0])
            self.assertEqual(len(s), 11)
            s.remove(nodes[1])
            with self.assertRaises(KeyError):
                s.remove(nodes[1])
            s.add(Node)
            s.add(Slotted)
            s.add(Node)
            self.assertEqual(len(s), 12)

    def test_constructors(self):
        nodes = [Node(i) for i in range(8)]
        twice = nodes + nodes[::-1]
        for i in range(N):
            for make in (set, frozenset):
                for src in (nodes, tuple(nodes), twice, tuple(twice)):
                    s = make(src)
                    self.assertEqual(len(s), 8)
                    self.assertTrue(all(x in s for x in nodes))
                    self.assertEqual(sorted(x.v for x in s), list(range(8)))
            mixed = set([nodes[0], 1, "a", None, nodes[0], 1, Node, (1, 2), nodes[1]])
            self.assertEqual(len(mixed), 7)
            self.assertEqual(len({x for x in twice}), 8)

    def test_own_hash_is_called(self):
        keys = [Keyed(i % 4) for i in range(8)]
        Keyed.hashes = Keyed.eqs = 0
        for i in range(N):
            s = set(keys)
            self.assertEqual(len(s), 4)
        self.assertEqual(Keyed.hashes, N * 8)
        self.assertEqual(Keyed.eqs, N * 4)
        Keyed.hashes = Keyed.eqs = 0
        for i in range(N):
            s = set()
            for k in keys:
                s.add(k)
        self.assertEqual(Keyed.hashes, N * 8)
        self.assertEqual(Keyed.eqs, N * 4)
        both = [Node(1), keys[0], Node(2), keys[4]]
        Keyed.hashes = Keyed.eqs = 0
        for i in range(N):
            self.assertEqual(len(set(both)), 3)
            self.assertEqual(len(frozenset(both)), 3)
        self.assertEqual(Keyed.hashes, N * 4)
        self.assertEqual(Keyed.eqs, N * 2)

    def test_identity_hash_with_own_eq(self):
        a, b = EqOnly(1), EqOnly(1)
        for i in range(N):
            s = set([a, b, a])
            self.assertEqual(len(s), 2)
            s.add(b)
            s.add(a)
            self.assertEqual(len(s), 2)
            self.assertIn(a, s)
            d = {(a, 1): "a", (b, 1): "b"}
            self.assertEqual(d[(a, 1)], "a")
            self.assertEqual(d[(b, 1)], "b")

    def test_unhashable(self):
        u = Unhashable()
        n = Node(0)
        for i in range(N):
            with self.assertRaises(TypeError):
                set([n, u])
            with self.assertRaises(TypeError):
                frozenset((n, [1]))
            s = {n}
            with self.assertRaises(TypeError):
                s.add(u)
            with self.assertRaises(TypeError):
                {(n, u): 1}
            self.assertEqual(s, {n})

    def test_hash_added_later(self):
        class Late:
            def __init__(self, v):
                self.v = v

        xs = [Late(1), Late(1)]
        seen = []
        for i in range(N):
            if i == N // 2:
                Late.__hash__ = lambda self: 7
                Late.__eq__ = lambda self, other: self.v == other.v
            seen.append(len(set(xs)))
            s = set()
            s.add(xs[0])
            s.add(xs[1])
            seen.append(len(s))
            seen.append(len({(xs[0], 0): 1, (xs[1], 0): 2}))
        half = N // 2
        self.assertEqual(seen, [2, 2, 2] * half + [1, 1, 1] * (N - half))


class Dicts(unittest.TestCase):
    def test_object_keys(self):
        nodes = [Node(i) for i in range(6)]
        for i in range(N):
            d = {}
            for x in nodes:
                d[x] = x.v
                d[x] = x.v + 1
            self.assertEqual(len(d), 6)
            self.assertEqual([d[x] for x in nodes], [1, 2, 3, 4, 5, 6])
            self.assertEqual(d.get(Node(0), "no"), "no")
            self.assertEqual(d.pop(nodes[0]), 1)
            self.assertNotIn(nodes[0], d)
            self.assertEqual(d.setdefault(nodes[0], 9), 9)
            self.assertEqual(list(d)[-1], nodes[0])

    def test_tuple_keys(self):
        a, b, c = Node(1), Node(2), Slotted(3)
        for i in range(N):
            d = {}
            d[(a, b)] = 1
            d[(b, a)] = 2
            d[(a, b)] = 3
            d[(a, 1, "x", None)] = 4
            d[(a, (b, c))] = 5
            self.assertEqual(len(d), 4)
            self.assertEqual(d[(a, b)], 3)
            self.assertEqual(d.get((b, a)), 2)
            self.assertEqual(d.get((a, c)), None)
            self.assertEqual(d[(a, 1, "x", None)], 4)
            self.assertEqual(d[(a, (b, c))], 5)
            self.assertIn((a, b), d)
            self.assertNotIn((Node(1), b), d)
            self.assertEqual(hash((a, b)), hash((a, b)))
            self.assertEqual(hash((a, 1, None)), hash((a, True, None)))
            s = {(a, b), (a, b), (b, a)}
            self.assertEqual(len(s), 2)

    def test_tuple_keys_across_builders(self):
        a, b = Node(1), Slotted(2)
        keys = [(a, b), (b, a), (a, 1, "x", None), (a,), (a, (b, 2))]
        for i in range(N):
            built = dict([(k, n) for n, k in enumerate(keys)])
            zipped = dict(zip(keys, range(5)))
            made = dict.fromkeys(keys, 0)
            s = set(keys)
            f = frozenset(keys)
            self.assertEqual(built[(a, b)], 0)
            self.assertEqual(built[(b, a)], 1)
            self.assertEqual(zipped[(a, 1, "x", None)], 2)
            self.assertEqual(zipped.get((a,)), 3)
            self.assertEqual(built.get((a, (b, 2))), 4)
            self.assertIn((a, (b, 2)), made)
            self.assertIn((a, b), s)
            self.assertIn((b, a), f)
            self.assertEqual(built.__getitem__((a, b)), 0)
            self.assertEqual(hash((a, b)), hash(keys[0]))
            built[(a, b)] = 9
            self.assertEqual(len(built), 5)
            self.assertEqual(len(s | {(a, b)}), 5)

    def test_tuple_keys_with_own_hash(self):
        k1, k2 = Keyed(1), Keyed(1)
        n = Node(0)
        Keyed.hashes = Keyed.eqs = 0
        for i in range(N):
            d = {(n, k1): "first"}
            self.assertEqual(d[(n, k2)], "first")
        self.assertEqual(Keyed.hashes, N * 2)
        self.assertEqual(Keyed.eqs, N)

    def test_number_like_keys(self):
        n = Node(0)
        for i in range(N):
            d = {(n, 1): "int", (n, Num(2)): "num"}
            self.assertEqual(d[(n, True)], "int")
            self.assertEqual(d[(n, 1.0)], "int")
            self.assertEqual(d[(n, 2)], "num")
            self.assertEqual(len({(n, 1), (n, 1.0), (n, True)}), 1)


class Scans(unittest.TestCase):
    def test_same_class(self):
        nodes = [Node(i) for i in range(8)]
        last = nodes[-1]
        other = Node(7)
        t = tuple(nodes)
        for i in range(N):
            self.assertIn(last, nodes)
            self.assertIn(last, t)
            self.assertNotIn(other, nodes)
            self.assertNotIn(other, t)
            self.assertEqual(nodes.index(last), 7)
            self.assertEqual(nodes.count(last), 1)
            self.assertEqual(nodes.count(other), 0)
            self.assertEqual(t.index(nodes[3]), 3)
            self.assertEqual(t.count(nodes[3]), 1)
            with self.assertRaises(ValueError):
                nodes.index(other)
            xs = list(nodes)
            xs.remove(last)
            self.assertEqual(len(xs), 7)
            with self.assertRaises(ValueError):
                xs.remove(last)

    def test_mixed_items(self):
        n = Node(1)
        items = [1, "a", None, 2.5, True, b"x", Slotted(1), Node(1), (n,), [n], Num(3), n]
        for i in range(N):
            self.assertIn(n, items)
            self.assertEqual(items.index(n), 11)
            self.assertEqual(items.count(n), 1)
            self.assertIn(Num(3), items)
            self.assertEqual(items.index(3), 10)
            self.assertNotIn(Node(1), items[:6])

    def test_items_with_their_own_eq(self):
        class Yes:
            asked = 0

            def __eq__(self, other):
                Yes.asked += 1
                return True

            __hash__ = None

        n = Node(1)
        items = [Node(0), Slotted(0), Yes(), n]
        t = tuple(items)
        Yes.asked = 0
        for i in range(N):
            self.assertIn(n, items)
            self.assertIn(n, t)
            self.assertEqual(items.index(n), 2)
            self.assertEqual(items.count(n), 2)
            xs = list(items)
            xs.remove(n)
            self.assertIs(xs[2], n)
        self.assertEqual(Yes.asked, N * 5)

    def test_needle_with_its_own_eq(self):
        a = EqOnly(1)
        items = [Node(1), EqOnly(2), EqOnly(1)]
        EqOnly.asked = 0
        for i in range(N):
            self.assertIn(a, items)
            self.assertEqual(items.index(a), 2)
            self.assertEqual(items.count(a), 1)
        self.assertGreaterEqual(EqOnly.asked, N * 9)

    def test_subclass_item(self):
        class Loud(Node):
            def __eq__(self, other):
                return isinstance(other, Node) and self.v == other.v

            __hash__ = Node.__hash__

        n = Node(5)
        items = [Node(1), Loud(5)]
        for i in range(N):
            self.assertIn(n, items)
            self.assertEqual(items.index(n), 1)
            self.assertEqual(items.count(n), 1)
            self.assertIn(n, tuple(items))

    def test_eq_added_later(self):
        class Late:
            def __init__(self, v):
                self.v = v

        items = [Late(1), Late(2), Late(3)]
        needle = Late(3)
        seen = []
        for i in range(N):
            if i == N // 2:
                Late.__eq__ = lambda self, other: self.v == other.v
            seen.append(needle in items)
            seen.append(items.count(needle))
            seen.append(needle in tuple(items))
        half = N // 2
        self.assertEqual(seen, [False, 0, False] * half + [True, 1, True] * (N - half))

    def test_class_reassigned(self):
        class Plain:
            pass

        class Same:
            def __eq__(self, other):
                return True

            __hash__ = None

        items = [Plain(), Plain()]
        needle = Plain()
        seen = []
        for i in range(N):
            if i == N // 2:
                items[1].__class__ = Same
            seen.append(needle in items)
        half = N // 2
        self.assertEqual(seen, [False] * half + [True] * (N - half))


if __name__ == "__main__":
    unittest.main()
