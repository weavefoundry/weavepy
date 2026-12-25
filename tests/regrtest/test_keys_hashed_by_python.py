"""Dictionary and set operations on keys whose ``__hash__`` and ``__eq__``
run Python code, and reads of dict subclasses, from hot loops: the answers,
the calls made, and what a method that raises or changes the table does."""

import unittest
from collections import OrderedDict

N = 400


class Key:
    calls = []

    def __init__(self, n):
        self.n = n

    def __hash__(self):
        h = 7
        for part in (self.n, "k"):
            h = h * 31 + len(str(part))
        Key.calls.append("h")
        return h

    def __eq__(self, other):
        Key.calls.append("e")
        if not isinstance(other, Key):
            return NotImplemented
        for x, y in ((self.n, other.n),):
            if x != y:
                return False
        return True


def counted(f, *args):
    del Key.calls[:]
    r = f(*args)
    return r, "".join(Key.calls)


class KeyTest(unittest.TestCase):
    def setUp(self):
        self.keys = [Key(i) for i in range(4)]
        self.d = {k: k.n for k in self.keys}

    def test_operations(self):
        d, s, f = self.d, set(self.keys), frozenset(self.keys)
        ls = list(self.keys)
        for i in range(N):
            k, new = Key(i % 4), Key(99)
            self.assertIn(k, d)
            self.assertIn(k, s)
            self.assertIn(k, f)
            self.assertIn(k, ls)
            self.assertNotIn(new, d)
            self.assertNotIn(new, s)
            self.assertNotIn(new, tuple(ls))
            self.assertEqual(d[k], i % 4)
            self.assertEqual(d.get(k), i % 4)
            self.assertIsNone(d.get(new))
            self.assertEqual(ls.index(k), i % 4)
            d[k] = i % 4
            self.assertEqual(len(d), 4)
            self.assertIs(next(iter(d)), self.keys[0])
            s.add(k)
            self.assertEqual(len(s), 4)
            m = {**d, k: "x", new: "y"}
            self.assertEqual(len(m), 5)
            self.assertEqual(m[k], "x")
            self.assertEqual({k: 1, Key(i % 4): 2}, {k: 2})
            d[new] = 1
            self.assertEqual(d.pop(new), 1)

    def test_calls_made(self):
        def look(d, k):
            return k in d

        def get(d, k):
            return d[k]

        def store(d, k):
            d[k] = 5

        def lit(d, k):
            return {k: 1}

        one = {Key(3): 5}
        k = Key(3)
        for _ in range(N):
            self.assertEqual(counted(look, one, k), (True, "he"))
            self.assertEqual(counted(get, one, k), (5, "he"))
            self.assertEqual(counted(store, one, k), (None, "he"))
            self.assertEqual(counted(lit, one, k)[1], "h")
            self.assertEqual(counted(look, {Key(33): 1}, k), (False, "h"))

    def test_merges_use_stored_hashes(self):
        def merge(d, k):
            return {**d, k: 1}

        def update(d, e):
            d.update(e)
            return len(d)

        def display(d, e):
            return {**d, **e}

        base, other = {Key(1): 0}, {Key(55): 1}
        k = Key(555)
        for _ in range(N):
            self.assertEqual(counted(merge, base, k)[1], "h")
            d = dict(base)
            self.assertEqual(counted(update, d, other), (2, ""))
            self.assertEqual(counted(update, d, other), (2, ""))
            again = {Key(55): 7}
            self.assertEqual(counted(update, d, again), (2, "e"))
            self.assertEqual(counted(display, base, other)[1], "")

    def test_hash_results(self):
        class H:
            def __init__(self, v):
                self.v = v

            def __hash__(self):
                for v in (self.v,):
                    r = v
                return r

            def __eq__(self, other):
                for v in (self.v,):
                    pass
                return self is other

        class Int(int):
            pass

        for _ in range(N):
            for v in (-1, 2**70, True, Int(12), 5):
                h = H(v)
                self.assertEqual(hash(h), -2 if v == -1 else hash(v))
                self.assertIn(h, {h: 1})
                self.assertIn(h, {h})
                self.assertNotIn(H(v), {h: 1})
            with self.assertRaisesRegex(TypeError, "should return an integer"):
                H("x") in {1: 2}
            with self.assertRaisesRegex(TypeError, "should return an integer"):
                {H(None): 1}

    def test_raising(self):
        class Bad:
            def __init__(self, n, how):
                self.n = n
                self.how = how

            def __hash__(self):
                for h in ("hash",):
                    if h == self.how:
                        raise KeyError("h", self.n)
                return 3

            def __eq__(self, other):
                for h in ("eq",):
                    if h == self.how:
                        raise ValueError("e", self.n)
                return self.n == other.n

        good, eq, hsh = Bad(1, ""), Bad(2, "eq"), Bad(3, "hash")
        d, s, ls = {eq: 1}, {eq}, [eq]
        seen = []
        for i in range(N):
            for what, k, exc in ((d, good, ValueError), (s, good, ValueError),
                                 (ls, good, ValueError), (d, hsh, KeyError), (s, hsh, KeyError)):
                try:
                    k in what
                except exc as e:
                    seen.append(e.args[0])
                else:
                    self.fail("no error")
            for f in (lambda: d[good], lambda: {**d, good: 1}, lambda: {eq: 1, good: 2},
                      lambda: d.get(good), lambda: d.update({good: 1})):
                with self.assertRaises(ValueError):
                    f()
            for f in (lambda: {hsh: 1}, lambda: {**d, hsh: 1}, lambda: d[hsh]):
                with self.assertRaises(KeyError):
                    f()
            self.assertEqual((len(d), len(s)), (1, 1))
        self.assertEqual(seen, ["e", "e", "e", "h", "h"] * N)

    def test_eq_answers(self):
        class Yes:
            def __bool__(self):
                return True

        class K:
            def __init__(self, r):
                self.r = r
                self.asked = 0

            def __hash__(self):
                return 1

            def __eq__(self, other):
                for _ in range(1):
                    self.asked += 1
                return self.r

        for _ in range(N):
            a, b = K(NotImplemented), K(NotImplemented)
            self.assertNotIn(a, {b: 1})
            self.assertEqual((a.asked, b.asked), (1, 1))
            self.assertIn(a, {a: 1})
            self.assertIn(a, {K(Yes()): 1})
            self.assertNotIn(a, {K([]): 1})

    def test_eq_changes_the_dict(self):
        class C:
            d = None

            def __hash__(self):
                return 9

            def __eq__(self, other):
                for _ in range(1):
                    if C.d:
                        C.d.clear()
                return True

        for _ in range(N):
            k = C()
            C.d = {k: 1}
            self.assertNotIn(C(), C.d)
            C.d = {k: 1}
            with self.assertRaises(KeyError):
                C.d[C()]
            C.d = {k: 1}
            C.d[C()] = 4
            self.assertEqual(len(C.d), 1)


class SubclassTest(unittest.TestCase):
    def test_missing_keys(self):
        class D(dict):
            pass

        class M(dict):
            def __missing__(self, k):
                return ("missing", k)

        o, d, m = OrderedDict(a=1), D(a=1), M(a=1)
        for i in range(N):
            for c in (o, d):
                for k in ("b", i, (1, i), b"x"):
                    with self.assertRaises(KeyError) as e:
                        c[k]
                    self.assertEqual(e.exception.args, (k,))
                try:
                    c["zz"]
                except KeyError:
                    pass
                else:
                    self.fail("no error")
                self.assertEqual(c["a"], 1)
            self.assertEqual(m["b"], ("missing", "b"))

    def test_getitem_of_a_container_subclass(self):
        class Recent(OrderedDict):
            def __getitem__(self, k):
                v = super().__getitem__(k)
                self.move_to_end(k)
                return v

        class L(list):
            def __getitem__(self, i):
                return super().__getitem__(i % len(self))

        class S(str):
            def __getitem__(self, i):
                for c in str.__getitem__(self, i):
                    return c * 2

        r, ls, s = Recent.fromkeys("abc", 1), L([1, 2, 3]), S("xyz")
        for i in range(N):
            k = "abc"[i % 3]
            self.assertEqual(r[k], 1)
            self.assertEqual(next(reversed(r)), k)
            self.assertEqual(ls[i], i % 3 + 1)
            self.assertEqual(s[i % 3], "xyz"[i % 3] * 2)
            with self.assertRaises(KeyError):
                r["z"]

    def test_ordered_dict_equality(self):
        class O2(OrderedDict):
            def __eq__(self, other):
                return "mine"

            __hash__ = None

        nan = float("nan")
        a, b = OrderedDict(a=1, b=[2]), OrderedDict(a=1, b=[2])
        c, d = OrderedDict(b=[2], a=1), {"b": [2], "a": 1}
        x, y = OrderedDict([(1, nan), ((2, 3), 4)]), OrderedDict([(1, nan), ((2, 3), 4)])
        for _ in range(N):
            self.assertTrue(a == b)
            self.assertFalse(a != b)
            self.assertFalse(a == c)
            self.assertTrue(a != c)
            self.assertTrue(a == d)
            self.assertTrue(d == c)
            self.assertTrue(x == y)
            self.assertFalse(a == x)
            self.assertFalse(OrderedDict() == a)
            self.assertTrue(OrderedDict() == OrderedDict())
            self.assertEqual(a == O2(), "mine")
            self.assertEqual(O2() == a, "mine")

    def test_vars_of_a_class_with_getattr(self):
        class G:
            def __init__(self):
                self.a = 1

            def __getattr__(self, n):
                return n

        class Slots:
            __slots__ = ("a",)

            def __getattr__(self, n):
                if n == "__dict__":
                    return {"from": "hook"}
                raise AttributeError(n)

        g = G()
        for i in range(N):
            self.assertIs(vars(g), g.__dict__)
            self.assertEqual(len(vars(g)), 1 + (i > 0))
            vars(g)["b"] = i
            self.assertEqual(g.b, i)
            self.assertEqual(vars(Slots()), {"from": "hook"})


if __name__ == "__main__":
    unittest.main()
