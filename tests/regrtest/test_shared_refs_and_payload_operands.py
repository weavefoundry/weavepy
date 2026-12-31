"""References shared among many to one object, dictionaries keyed by built-in
functions and bound methods, calls that forward a dict subclass's items, and
dictionary displays of many pairs, and operators on instances of classes over
str, tuple, and list, each in loops long enough to compile."""

import gc
import operator
import unittest
import weakref
from collections import OrderedDict, namedtuple

ROUNDS = 1500


class Thing:
    def go(self):
        return self


class ManyRefsToOneObject(unittest.TestCase):
    def test_a_plain_ref_is_shared_whatever_else_watches(self):
        x = Thing()
        with_callbacks = [weakref.ref(x, lambda r: None) for _ in range(300)]
        plain = weakref.ref(x)
        for _ in range(ROUNDS):
            self.assertIs(weakref.ref(x), plain)
        self.assertEqual(len(set(map(id, with_callbacks))), 300)
        self.assertEqual(weakref.getweakrefcount(x), 301)
        self.assertEqual(
            sorted(map(id, weakref.getweakrefs(x))),
            sorted(map(id, [plain] + with_callbacks)),
        )
        del with_callbacks
        gc.collect()
        self.assertEqual(weakref.getweakrefcount(x), 1)

    def test_a_new_ref_after_the_shared_one_dies(self):
        x = Thing()
        for _ in range(ROUNDS):
            r = weakref.ref(x)
            self.assertIs(r(), x)
            self.assertIs(weakref.ref(x), r)
            del r
        self.assertEqual(weakref.getweakrefcount(x), 0)

    def test_subclass_refs_and_proxies_are_not_the_plain_ref(self):
        class Ref(weakref.ref):
            pass

        x = Thing()
        mine = Ref(x)
        plain = weakref.ref(x)
        proxy = weakref.proxy(x)
        self.assertIsNot(mine, plain)
        self.assertIsNot(Ref(x), mine)
        self.assertIs(weakref.proxy(x), proxy)
        self.assertIs(weakref.ref(x), plain)
        self.assertIs(type(weakref.ref(x)), weakref.ref)
        f = lambda: 1
        call = weakref.proxy(f)
        self.assertIs(weakref.proxy(f), call)
        self.assertEqual(call(), 1)

    def test_callbacks_run_newest_first_and_the_dead_ones_do_not(self):
        seen = []
        x = Thing()
        refs = [
            weakref.ref(x, lambda r, i=i: seen.append(i)) for i in range(40)
        ]
        del refs[::2]
        gc.collect()
        del x
        gc.collect()
        self.assertEqual(seen, list(range(39, 0, -2)))
        self.assertTrue(all(r() is None for r in refs))

    def test_a_resurrected_name_gets_refs_of_its_own(self):
        kept = []
        for _ in range(ROUNDS):
            x = Thing()
            r = weakref.ref(x)
            self.assertIs(r(), x)
            kept.append(r)
            del x
            self.assertIsNone(r())
            if len(kept) > 5:
                kept.clear()


class FunctionKeys(unittest.TestCase):
    def test_built_in_functions_as_keys(self):
        table = {operator.gt: "gt", operator.lt: "lt", len: "len",
                 str.upper: "upper", dict.fromkeys: "fromkeys"}
        keys = [operator.gt, operator.lt, len, str.upper]
        want = ["gt", "lt", "len", "upper"]
        for _ in range(ROUNDS):
            self.assertEqual([table[k] for k in keys], want)
            self.assertIn(len, table)
            self.assertNotIn(max, table)
            self.assertIsNone(table.get(operator.ge))
        self.assertEqual({k for k in (len, len, max)}, {max, len})
        with self.assertRaises(KeyError) as caught:
            table[max]
        self.assertEqual(caught.exception.args, (max,))

    def test_a_dict_subclass_keyed_by_functions(self):
        class Frozen(dict):
            def __setitem__(self, key, value):
                raise TypeError("frozen")

        table = Frozen({operator.gt: 1, len: 2, Thing: 3})
        for _ in range(ROUNDS):
            self.assertEqual(table[operator.gt], 1)
            self.assertEqual(table[len], 2)
            self.assertEqual(table[Thing], 3)
        with self.assertRaises(KeyError):
            table[max]

    def test_keys_equal_to_a_built_in_function(self):
        class Same:
            def __init__(self, other):
                self.other = other

            def __hash__(self):
                return hash(self.other)

            def __eq__(self, other):
                return self.other is other

        table = {Same(len): "same"}
        for _ in range(200):
            self.assertEqual(table[len], "same")
            self.assertIn(len, table)
            self.assertNotIn(max, table)

    def test_bound_methods_as_keys(self):
        a, b = Thing(), Thing()
        table = {a.go: "a", b.go: "b"}
        for _ in range(ROUNDS):
            self.assertEqual(table[a.go], "a")
            self.assertEqual(table[b.go], "b")
            self.assertNotIn(Thing().go, table)
        numbers, others = [], []
        names = {numbers.append: 1, others.append: 2}
        self.assertEqual(len(names), 2)
        self.assertEqual(names[numbers.append], 1)
        self.assertEqual(names[others.append], 2)

    def test_a_bound_method_does_not_hash_its_object(self):
        class Loud:
            hashed = 0

            def __eq__(self, other):
                return True

            def __hash__(self):
                Loud.hashed += 1
                return 7

            def go(self):
                pass

        class Unhashable:
            __hash__ = None

            def go(self):
                pass

        a, b, c = Loud(), Loud(), Unhashable()
        table = {a.go: 1, c.go: 3}
        for _ in range(200):
            self.assertEqual(table[a.go], 1)
            self.assertNotIn(b.go, table)
            self.assertEqual(table[c.go], 3)
            self.assertEqual(hash(a.go), hash(a.go))
        self.assertEqual(Loud.hashed, 0)


class Frozen(dict):
    __slots__ = ()

    def __setitem__(self, key, value):
        raise TypeError("frozen")


class Renamed(dict):
    def __iter__(self):
        return iter(("z",))

    def keys(self):
        return ["z"]

    def __getitem__(self, key):
        return "renamed"


def target(a, b=2, *rest, c=3, **more):
    return a, b, rest, c, more


def plain(a, b=2, c=3):
    return a, b, c


def forward(f, *args, **kwargs):
    kwargs = Frozen(kwargs)
    return f(*args, **kwargs)


def forward_local(f, args, mapping):
    return f(*args, **mapping)


class ForwardedDictSubclasses(unittest.TestCase):
    def test_items_of_a_dict_subclass(self):
        for i in range(ROUNDS):
            self.assertEqual(
                forward(target, i, c=5, d=6), (i, 2, (), 5, {"d": 6})
            )
            self.assertEqual(forward(plain, i, c=5), (i, 2, 5))
            self.assertEqual(forward(plain, i), (i, 2, 3))
            self.assertEqual(forward(dict, a=i), {"a": i})

    def test_what_the_callee_gets_is_its_own(self):
        def change(**kw):
            kw["added"] = 1
            return kw

        mapping = Frozen(x=1)
        for _ in range(ROUNDS):
            got = forward_local(change, (), mapping)
            self.assertIs(type(got), dict)
            self.assertEqual(got, {"x": 1, "added": 1})
        self.assertEqual(mapping, {"x": 1})

    def test_classes_and_generators(self):
        class Point:
            def __init__(self, x, y=0):
                self.x, self.y = x, y

        def steps(n, by=1):
            for i in range(0, n, by):
                yield i

        for i in range(ROUNDS):
            p = forward_local(Point, (i,), Frozen(y=4))
            self.assertEqual((p.x, p.y), (i, 4))
            self.assertEqual(
                list(forward_local(steps, (6,), Frozen(by=2))), [0, 2, 4]
            )

    def test_a_subclass_with_its_own_iteration(self):
        for _ in range(ROUNDS):
            self.assertEqual(
                forward_local(target, (1,), Renamed(q=1)),
                (1, 2, (), 3, {"z": "renamed"}),
            )
            self.assertEqual(
                forward_local(target, (1,), OrderedDict(c=1, q=2)),
                (1, 2, (), 1, {"q": 2}),
            )

    def test_errors(self):
        for _ in range(200):
            with self.assertRaises(TypeError) as caught:
                forward_local(plain, (1,), Frozen(a=1))
            self.assertIn("multiple values", str(caught.exception))
            with self.assertRaises(TypeError) as caught:
                forward_local(plain, (1,), Frozen(nope=1))
            self.assertIn("unexpected keyword", str(caught.exception))
            with self.assertRaises(TypeError):
                forward_local(target, (1,), Frozen({1: 2}))


def shapes(alpha, gamma, beta=0, /, *, delta=1, sigma=2, **more):
    return alpha, gamma, beta, delta, sigma, more


class KeywordNames(unittest.TestCase):
    def test_names_of_one_length_and_last_letter(self):
        # (`delta`, `sigma`, `gamma`, and `omega` are alike to a filter by
        # length and last letter.)
        for i in range(ROUNDS):
            kw = {"omega": i, "sigma": 5, "gamma": 6, "a": 7}
            self.assertEqual(
                shapes(1, 2, **kw),
                (1, 2, 0, 1, 5, {"omega": i, "gamma": 6, "a": 7}),
            )
            self.assertEqual(
                shapes(1, 2, 3, **{"delta": 4, "": 1}),
                (1, 2, 3, 4, 2, {"": 1}),
            )

    def test_order_of_the_rest(self):
        kw = {"zz": 1, "c": 2, "yy": 3, "b": 4, "xx": 5}
        for _ in range(ROUNDS):
            got = target(0, **kw)
            self.assertEqual(got[:4], (0, 4, (), 2))
            self.assertEqual(list(got[4]), ["zz", "yy", "xx"])


class Displays(unittest.TestCase):
    def test_dictionaries_of_nine_to_twenty_pairs(self):
        for i in range(ROUNDS):
            nine = {"a": i, "b": 2, "c": 3, "d": 4, "e": 5, "f": 6, "g": 7,
                    "h": 8, "i": 9}
            self.assertEqual(list(nine), list("abcdefghi"))
            self.assertEqual(nine["a"] + nine["i"], i + 9)
            many = {"a": 1, "b": 2, "c": 3, "d": 4, "e": 5, "f": 6, "g": 7,
                    "h": 8, "i": 9, "j": 10, "k": 11, "l": 12, "m": 13,
                    "n": 14, "o": 15}
            self.assertEqual(sum(many.values()), 120)
            many = {"a": 1, "b": 2, "c": 3, "d": 4, "e": 5, "f": 6, "g": 7,
                    "h": 8, "i": 9, "j": 10, "k": 11, "l": 12, "m": 13,
                    "n": 14, "o": 15, "p": 16, "q": 17, "r": 18, "s": 19,
                    "t": 20}
            self.assertEqual(sum(many.values()), 210)
            many["z"] = many.pop("a")
            self.assertEqual(list(many)[-1], "z")

    def test_repeated_and_unlike_keys(self):
        for i in range(ROUNDS):
            d = {1: "a", True: "b", 1.0: "c", 2: 1, 3: 1, 4: 1, 5: 1, 6: 1,
                 7: 1, i + 8: 1, None: 1, (1, 2): i}
            self.assertEqual(d[1], "c")
            self.assertEqual(len(d), 10)
            self.assertIs(next(iter(d)), 1)
            self.assertEqual(d[1, 2], i)

    def test_a_merge_of_nine_pairs_and_more(self):
        base = {"a": 0, "z": 0, "q": 0}
        for i in range(ROUNDS):
            d = {**base, "a": i, "b": 2, "c": 3, "d": 4, "e": 5, "f": 6,
                 "g": 7, "h": 8, "i": 9, "z": 10}
            self.assertEqual(list(d), list("azqbcdefghi"))
            self.assertEqual((d["a"], d["z"], d["q"]), (i, 10, 0))
        self.assertEqual(base, {"a": 0, "z": 0, "q": 0})

    def test_a_call_with_many_keywords(self):
        def f(**kw):
            return kw

        for i in range(ROUNDS):
            more = {"y": i}
            got = f(**{"a": 1, "b": 2, "c": 3, "d": 4, "e": 5, "f": 6,
                       "g": 7, "h": 8, "i": 9, "j": 10}, **more)
            self.assertEqual(len(got), 11)
            self.assertEqual(got["y"], i)


Pair = namedtuple("Pair", "a b")
Other = namedtuple("Other", "a b")


class Text(str):
    __slots__ = ()


class Loud(str):
    def __eq__(self, other):
        return "loud"

    __hash__ = str.__hash__


class Reflected(str):
    def __radd__(self, other):
        return ("radd", str(other))


class Items(list):
    pass


class Kept(list):
    def __delitem__(self, index):
        self.append(("del", index))


class Payloads(unittest.TestCase):
    def test_equality(self):
        p, q, o = Pair(1, "x"), Pair(1, "y"), Other(1, "x")
        t, u = Text("id"), Text("name")
        for _ in range(ROUNDS):
            self.assertTrue(p == (1, "x"))
            self.assertTrue((1, "x") == p)
            self.assertFalse(p != o)
            self.assertFalse(p == q)
            self.assertFalse(p == [1, "x"])
            self.assertTrue(p != None)  # noqa: E711
            self.assertTrue(t == "id")
            self.assertTrue("id" == t)
            self.assertTrue(t != u)
            self.assertFalse(t == b"id")
            self.assertTrue(Items([1]) == [1])
            self.assertFalse(Items([1]) == (1,))

    def test_items_that_compare_in_python(self):
        class Any:
            def __eq__(self, other):
                return True

        for _ in range(300):
            self.assertTrue(Pair(1, Any()) == (1, 2))
            self.assertTrue(Pair(1, float("nan")) != (1, float("nan")))

    def test_a_comparison_of_its_own(self):
        s = Loud("a")
        for _ in range(ROUNDS):
            self.assertEqual(s == "b", "loud")
            self.assertEqual("b" == s, "loud")

    def test_concatenation(self):
        t, r = Text("ab"), Reflected("cd")
        for _ in range(ROUNDS):
            for got, want in (
                (t + "x", "abx"), ("x" + t, "xab"), (t + t, "abab"),
                (t + Text(""), "ab"), (Text("") + "", ""),
            ):
                self.assertIs(type(got), str)
                self.assertEqual(got, want)
            self.assertEqual("x" + r, ("radd", "x"))
            both = Pair(1, 2) + (3,)
            self.assertIs(type(both), tuple)
            self.assertEqual(both, (1, 2, 3))
            self.assertIs(type(Pair(1, 2) + ()), tuple)
            self.assertIs(type(() + Pair(1, 2)), tuple)
            self.assertEqual((0,) + Pair(1, 2), (0, 1, 2))
        with self.assertRaises(TypeError):
            t + 1
        with self.assertRaises(TypeError):
            Pair(1, 2) + [3]

    def test_deletion(self):
        for _ in range(ROUNDS):
            xs = Items(range(8))
            del xs[6:]
            del xs[0]
            del xs[-1]
            del xs[:1]
            self.assertEqual(xs, [2, 3, 4])
            del xs[::2]
            self.assertEqual(xs, [3])
            self.assertIs(type(xs), Items)
            k = Kept([1, 2])
            del k[0]
            self.assertEqual(k, [1, 2, ("del", 0)])
        with self.assertRaises(IndexError):
            del Items()[0]

    def test_deleted_items_are_released(self):
        class Watched:
            def __del__(self):
                gone.append(self.n)

        def three():
            xs = Items()
            for n in range(3):
                w = Watched()
                w.n = n
                xs.append(w)
            return xs

        for _ in range(200):
            gone = []
            xs = three()
            del xs[1:]
            self.assertEqual(sorted(gone), [1, 2])
            del xs[0]
            self.assertEqual(sorted(gone), [0, 1, 2])


if __name__ == "__main__":
    unittest.main()
