"""Keys whose class borrows a builtin's hash or equality.

``__hash__ = object.__hash__`` beside an ``__eq__`` of the class's own, and
subclasses of ``str`` that keep its hash and equality, as dictionary keys and
set members.  Each loop runs often enough to be compiled.
"""

import unittest

N = 600


class Column:
    """Compares into an expression, as SQLAlchemy's columns do."""

    calls = 0

    def __init__(self, name):
        self.name = name

    def __eq__(self, other):
        Column.calls += 1
        return ("eq", self, other)

    def __ne__(self, other):
        return ("ne", self, other)

    __hash__ = object.__hash__


class Never(Column):
    def __eq__(self, other):
        return False

    __hash__ = object.__hash__


class Missing(dict):
    def __missing__(self, key):
        r = self[key] = len(self)
        return r


class Int(int):
    __hash__ = object.__hash__


class Name(str):
    __slots__ = ()


class Loud(str):
    def __eq__(self, other):
        return str.__eq__(self, other)

    def __hash__(self):
        return str.__hash__(self)


class Upper(str):
    def __getitem__(self, i):
        return str.__getitem__(self, i).upper()


class BorrowedHash(unittest.TestCase):
    def setUp(self):
        Column.calls = 0

    def test_lookup_finds_the_same_object(self):
        cols = [Column(f"c{i}") for i in range(20)]

        def run():
            for _ in range(N // 20):
                d = {c: i for i, c in enumerate(cols)}
                m = Missing(d)
                for i, c in enumerate(cols):
                    if d[c] != i or m[c] != i or d.get(c) != i:
                        return c.name
                    if c not in d or c not in m:
                        return c.name
                    d[c] = -i
                    if d.pop(c) != -i:
                        return c.name
                    if c in d:
                        return c.name
            return None

        self.assertIsNone(run())
        self.assertEqual(Column.calls, 0)

    def test_sets(self):
        cols = [Column(f"c{i}") for i in range(20)]

        def run():
            for _ in range(N // 20):
                s = set()
                for c in cols:
                    s.add(c)
                    s.add(c)
                if len(s) != 20 or set(cols) != s or set(cols) - s:
                    return False
                for c in cols:
                    if c not in s:
                        return False
                    s.discard(c)
                if s:
                    return False
            return True

        self.assertTrue(run())

    def test_equal_hashes_ask_eq(self):
        a = Column("a")

        class Twin:
            def __hash__(self):
                return hash(a)

            def __eq__(self, other):
                return other is a

        class Stranger:
            def __hash__(self):
                return hash(a)

            def __eq__(self, other):
                return False

        def run():
            for _ in range(N):
                if {Twin(): 5}.get(a) != 5:
                    return "twin"
                if {Stranger(): 5}.get(a) is not None:
                    return "stranger"
                if {hash(a): 7}.get(a) != 7:
                    return "int"
            return None

        # The stored key is asked first; an int leaves it to a's own __eq__,
        # whose answer, an expression, is true.
        self.assertIsNone(run())
        n = Never("n")
        for _ in range(N):
            self.assertIsNone({hash(n): 7}.get(n))

    def test_missing(self):
        def run():
            for _ in range(N):
                m = Missing()
                a, b = Column("a"), Column("b")
                if (m[a], m[b], m[a], m[b]) != (0, 1, 0, 1):
                    return False
                try:
                    {a: 1}[b]
                except KeyError as e:
                    if e.args[0] is not b:
                        return False
                else:
                    return False
            return True

        self.assertTrue(run())

    def test_int_with_objects_hash(self):
        a, b = Int(5), Int(5)
        for _ in range(N):
            d = {a: 1}
            self.assertEqual(d[a], 1)
            self.assertEqual(hash(a) == hash(b), False)
            self.assertNotIn(b, d)
            self.assertEqual(int(a), 5)

    def test_hash_replaced_later(self):
        class C:
            def __eq__(self, other):
                return isinstance(other, C)

            __hash__ = object.__hash__

        a, b = C(), C()

        def run(want):
            for _ in range(N):
                if (b in {a: 1}) is not want:
                    return False
            return True

        self.assertTrue(run(False))
        C.__hash__ = lambda self: 1
        self.assertTrue(run(True))
        C.__hash__ = object.__hash__
        self.assertTrue(run(False))
        C.__hash__ = None
        with self.assertRaises(TypeError):
            {a: 1}


    def test_inside_tuples(self):
        a, b = Column("a"), Column("b")

        def run():
            for _ in range(N):
                d = {(a, 1): "a1", (b, 1): "b1", (a, b): "ab"}
                if (d[a, 1], d[b, 1], d[a, b]) != ("a1", "b1", "ab"):
                    return False
                if (a, 2) in d or (b, a) in d or d.get((b, 1)) != "b1":
                    return False
                d[a, 1] = 5
                if len(d) != 3 or d.pop((a, 1)) != 5:
                    return False
            return True

        self.assertTrue(run())


class InPlaceSetOperators(unittest.TestCase):
    def test_frozenset_makes_a_new_one(self):
        class Holder:
            keys = frozenset()

        def run():
            for i in range(N):
                h = Holder()
                h.keys |= {"a"}
                h.keys |= {i}
                before = h.keys
                h.keys -= {"a"}
                h.keys ^= {i, "b"}
                h.keys &= frozenset("bc")
                if type(before) is not frozenset or before != {"a", i}:
                    return before
                if type(h.keys) is not frozenset or h.keys != {"b"}:
                    return h.keys
                s = t = {1}
                s |= frozenset((2,))
                if s is not t or t != {1, 2}:
                    return t
            return Holder.keys

        self.assertEqual(run(), frozenset())
        with self.assertRaises(TypeError):
            f = frozenset()
            f |= [1]


class StoredAndDeleted(unittest.TestCase):
    def test_list_subclass_items(self):
        class L(list):
            pass

        class Counted(list):
            stores = 0

            def __setitem__(self, i, v):
                Counted.stores += 1
                list.__setitem__(self, i, v)

        xs, ys = L([1, 2, 3]), Counted([1, 2, 3])

        def run():
            for i in range(N):
                xs[0] = i
                xs[-1] = str(i)
                ys[1] = i
            return list(xs), list(ys)

        self.assertEqual(run(), ([N - 1, 2, str(N - 1)], [1, N - 1, 3]))
        self.assertEqual(Counted.stores, N)
        with self.assertRaises(IndexError):
            xs[3] = 0

    def test_slots(self):
        class A:
            __slots__ = ("a", "b", "__weakref__")

        class B(A):
            __slots__ = ("c",)

        class D(A):
            pass

        def run(cls, name):
            for i in range(N):
                o = cls()
                o.a, o.b = i, [i]
                if name:
                    o.c = i
                    del o.c
                    if hasattr(o, "c"):
                        return "c"
                del o.a
                if hasattr(o, "a") or o.b != [i]:
                    return "a"
                o.a = -i
                if o.a != -i:
                    return "again"
                del o.b, o.a
                try:
                    del o.b
                except AttributeError:
                    pass
                else:
                    return "twice"
            return None

        self.assertIsNone(run(A, False))
        self.assertIsNone(run(B, True))
        self.assertIsNone(run(D, True))

    def test_slot_replaced_by_a_descriptor(self):
        class A:
            __slots__ = ("a",)

        deleted = []

        class Desc:
            def __get__(self, obj, cls):
                return 5

            def __set__(self, obj, value):
                pass

            def __delete__(self, obj):
                deleted.append(obj)

        def run(o):
            for i in range(N):
                o.a = i
                del o.a

        o = A()
        run(o)
        self.assertFalse(deleted)
        A.a = Desc()
        run(o)
        self.assertEqual(len(deleted), N)

    def test_own_delattr(self):
        class A:
            __slots__ = ("a",)
            seen = 0

            def __delattr__(self, name):
                A.seen += 1
                object.__delattr__(self, name)

        o = A()
        for i in range(N):
            o.a = i
            del o.a
        self.assertEqual(A.seen, N)

    def test_deleted_value_dies_at_once(self):
        class A:
            __slots__ = ("a",)

        dead = []

        class V:
            def __del__(self):
                dead.append(1)

        o = A()
        for i in range(N):
            o.a = V()
            del o.a
            self.assertEqual(len(dead), i + 1)


class StrSubclassKeys(unittest.TestCase):
    def test_lookup_both_ways(self):
        plain = ["id", "name", "caf\u00e9", ""]
        names = [Name(s) for s in plain]

        def run():
            for _ in range(N // 4):
                d = {s: i for i, s in enumerate(plain)}
                e = {s: i for i, s in enumerate(names)}
                for i in range(4):
                    p, n = plain[i], names[i]
                    if not d[p] == d[n] == e[p] == e[n] == i:
                        return p
                    if n not in d or p not in e or n not in set(plain):
                        return p
                    if d.get(Name(p)) != i:
                        return p
                if Name("other") in d or "other" in e:
                    return "other"
                e["id"] = "again"
                if len(e) != 4 or type(next(iter(e))) is not Name:
                    return "stored"
            return None

        self.assertIsNone(run())

    def test_own_equality(self):
        d = {"a": 1}
        for _ in range(N):
            self.assertEqual(d[Loud("a")], 1)
            self.assertEqual({Loud("a"): 2}["a"], 2)
            self.assertNotIn(Loud("b"), d)

    def test_index(self):
        class L(list):
            pass

        class T(tuple):
            pass

        s, u, xs, t = Name("h\u00e9llo"), Upper("hello"), L([1, 2]), T((3, 4))

        def run():
            for _ in range(N):
                if (s[0], s[1], s[-1], u[1]) != ("h", "\u00e9", "o", "E"):
                    return False
                if (xs[0], xs[-1], t[1], t[-2]) != (1, 2, 4, 3):
                    return False
                if type(s[0]) is not str or Name("xy")[1] != "y":
                    return False
                if L([5, 6])[1] != 6 or T((7,))[0] != 7:
                    return False
            return True

        self.assertTrue(run())
        for seq in (s, xs, t):
            with self.assertRaises(IndexError):
                seq[9]


if __name__ == "__main__":
    unittest.main()
