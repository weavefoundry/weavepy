"""`collections.abc.Mapping` subclasses handed to `dict`, `**` and their views.

`dict(m)`, `{**m}`, `f(**m)` and `d.update(m)` read a mapping through
`m.keys()` and `m[key]`. For a class that takes `keys` from `Mapping`
unchanged, the keys are `iter(m)`'s and no view or bound method is made;
`list`, `sorted`, `set` and the like over `m.keys()`, `m.values()` and
`m.items()` take what the view's generator would yield without making
it. These tests pin the results, the order of the calls a mapping sees,
which errors come out of `**`, and that a class or a view changed by
hand goes back to the long way round.
"""

import collections.abc as abc
import traceback
import unittest
from collections import ChainMap, OrderedDict, UserDict

ROUNDS = 300


class Wraps(abc.MutableMapping):
    def __init__(self, d=None):
        self._d = dict(d or {})

    def __getitem__(self, k):
        return self._d[k]

    def __setitem__(self, k, v):
        self._d[k] = v

    def __delitem__(self, k):
        del self._d[k]

    def __iter__(self):
        return iter(self._d)

    def __len__(self):
        return len(self._d)


class Logged(abc.Mapping):
    def __init__(self, d):
        self._d = d
        self.log = []

    def __getitem__(self, k):
        self.log.append("get")
        return self._d[k]

    def __iter__(self):
        self.log.append("iter")
        return iter(self._d)

    def __len__(self):
        self.log.append("len")
        return len(self._d)


class Sorted(abc.Mapping):
    """Keys from a generator, values computed."""

    def __init__(self, d):
        self._d = d

    def __getitem__(self, k):
        return self._d[k] * 2

    def __iter__(self):
        for k in sorted(self._d, reverse=True):
            yield k

    def __len__(self):
        return len(self._d)


class OwnKeys(abc.Mapping):
    def __init__(self, d):
        self._d = d

    def __getitem__(self, k):
        return self._d[k]

    def __iter__(self):
        return iter(self._d)

    def __len__(self):
        return len(self._d)

    def keys(self):
        return ["b", "a"]


class Fails(abc.Mapping):
    def __init__(self, exc):
        self.exc = exc

    def __getitem__(self, k):
        if k == "b":
            raise self.exc
        return 1

    def __iter__(self):
        return iter(["a", "b", "c"])

    def __len__(self):
        return 3


class Folded(abc.MutableMapping):
    """A case-insensitive mapping, as HTTP header classes are written."""

    def __init__(self, data=None):
        self._store = {}
        if data:
            self.update(data)

    def __setitem__(self, key, value):
        self._store[key.lower()] = (key, value)

    def __getitem__(self, key):
        return self._store[key.lower()][1]

    def __delitem__(self, key):
        del self._store[key.lower()]

    def __iter__(self):
        return (cased for cased, _ in self._store.values())

    def __len__(self):
        return len(self._store)


def kw(**k):
    return sorted(k.items())


def outcome(f):
    try:
        return f()
    except Exception as e:
        return type(e).__name__, str(e), type(e.__cause__).__name__


BASE = {"k%d" % i: i for i in range(7)}


class Results(unittest.TestCase):
    def check(self, make, pairs):
        keys = [k for k, _ in pairs]
        values = [v for _, v in pairs]
        want = dict(pairs)
        for _ in range(ROUNDS):
            m = make()
            self.assertEqual(dict(m), want)
            self.assertEqual(list(dict(m)), keys)
            self.assertEqual({**m}, want)
            self.assertEqual(kw(**m), sorted(pairs))
            d = {"zz": 0}
            d.update(m)
            self.assertEqual(d, {"zz": 0, **want})
            self.assertEqual(list(m.keys()), keys)
            self.assertEqual(list(m.values()), values)
            self.assertEqual(list(m.items()), pairs)
            self.assertEqual(sorted(m.items()), sorted(pairs))
            self.assertEqual(tuple(m.keys()), tuple(keys))
            self.assertEqual(sorted(set(m.values())), sorted(set(values)))
            self.assertEqual([k for k in m.keys()], keys)
            self.assertEqual([v for v in m.values()], values)
            self.assertEqual([(k, v) for k, v in m.items()], pairs)
            self.assertEqual(",".join(m.keys()), ",".join(keys))
            self.assertEqual(len(m.keys()), len(keys))
            self.assertEqual(dict(m.items()), want)
            self.assertEqual(list(zip(m.keys(), m.values())), pairs)
            self.assertTrue(m == want)

    def test_a_wrapped_dict(self):
        self.check(lambda: Wraps(BASE), list(BASE.items()))
        self.check(Wraps, [])

    def test_keys_from_a_generator(self):
        self.check(
            lambda: Sorted(BASE), [(k, BASE[k] * 2) for k in sorted(BASE, reverse=True)]
        )

    def test_a_user_dict_and_a_chain_map(self):
        self.check(lambda: UserDict(BASE), list(BASE.items()))
        both = ChainMap({"a": 1}, BASE)
        self.check(lambda: both, [(k, both[k]) for k in both])

    def test_folded_keys(self):
        self.check(lambda: Folded({"Aa": 1, "bB": 2}), [("Aa", 1), ("bB", 2)])

    def test_a_class_with_its_own_keys(self):
        for _ in range(ROUNDS):
            m = OwnKeys({"a": 1, "b": 2, "c": 3})
            self.assertEqual(list(dict(m).items()), [("b", 2), ("a", 1)])
            self.assertEqual(list({**m}.items()), [("b", 2), ("a", 1)])
            self.assertEqual(kw(**m), [("a", 1), ("b", 2)])

    def test_an_instance_with_its_own_keys(self):
        for _ in range(ROUNDS):
            m = Wraps(BASE)
            m.keys = lambda: ["k1"]
            self.assertEqual((dict(m), {**m}), ({"k1": 1}, {"k1": 1}))

    def test_a_class_that_gains_and_loses_keys(self):
        class Plain(abc.Mapping):
            def __init__(self):
                self._d = {"a": 1, "b": 2}

            def __getitem__(self, k):
                return self._d[k]

            def __iter__(self):
                return iter(self._d)

            def __len__(self):
                return 2

        for _ in range(ROUNDS):
            p = Plain()
            self.assertEqual(dict(p), {"a": 1, "b": 2})
            Plain.keys = lambda self: ["b"]
            self.assertEqual(dict(p), {"b": 2})
            del Plain.keys
            self.assertEqual(dict(p), {"a": 1, "b": 2})


class Calls(unittest.TestCase):
    def test_what_each_consumer_asks_of_the_mapping(self):
        seven = ["get"] * 7
        for _ in range(ROUNDS):
            m = Logged(dict(BASE))

            def asked(f):
                del m.log[:]
                f()
                return list(m.log)

            # Nothing but the keys and each value: no length is asked.
            self.assertEqual(asked(lambda: dict(m)), ["iter"] + seven)
            self.assertEqual(asked(lambda: {**m}), ["iter"] + seven)
            self.assertEqual(asked(lambda: kw(**m)), ["iter"] + seven)
            self.assertEqual(asked(lambda: {}.update(m)), ["iter"] + seven)
            # `list` and `sorted` ask a view its length first.
            self.assertEqual(asked(lambda: list(m.keys())), ["len", "iter"])
            self.assertEqual(asked(lambda: list(m.values())), ["len", "iter"] + seven)
            self.assertEqual(asked(lambda: sorted(m.items())), ["len", "iter"] + seven)
            self.assertEqual(asked(lambda: [v for v in m.values()]), ["iter"] + seven)

    def test_values_are_read_as_the_keys_come(self):
        order = []

        class Interleaved(abc.Mapping):
            def __getitem__(self, k):
                order.append(("get", k))
                return k

            def __iter__(self):
                for k in "ab":
                    order.append(("key", k))
                    yield k

            def __len__(self):
                return 2

        # A view's generator reads each value as its key comes.
        want = [("key", "a"), ("get", "a"), ("key", "b"), ("get", "b")]
        # `dict` and `**` list the keys first.
        listed = [("key", "a"), ("key", "b"), ("get", "a"), ("get", "b")]
        for _ in range(ROUNDS):
            for consume, order_wanted in (
                (lambda m: list(m.values()), want),
                (lambda m: list(m.items()), want),
                (lambda m: [v for v in m.values()], want),
                (lambda m: dict(m), listed),
                (lambda m: {**m}, listed),
                (lambda m: kw(**m), listed),
                (lambda m: {}.update(m), listed),
            ):
                del order[:]
                consume(Interleaved())
                self.assertEqual(order, order_wanted)


class Errors(unittest.TestCase):
    def test_an_error_from_getitem(self):
        for _ in range(ROUNDS):
            for exc in (ValueError("v"), IndexError("i")):
                name = type(exc).__name__
                shown = (name, str(exc), "NoneType")
                b = Fails(exc)
                for f in (
                    lambda: dict(b),
                    lambda: {**b},
                    lambda: kw(**b),
                    lambda: list(b.values()),
                    lambda: list(b.items()),
                    lambda: [v for v in b.values()],
                    lambda: sorted(b.items()),
                ):
                    self.assertEqual(outcome(f), shown)
                self.assertEqual(list(b.keys()), ["a", "b", "c"])

    def test_a_key_error_under_a_keyword_splat_reads_as_a_repeat(self):
        for _ in range(ROUNDS):
            b = Fails(KeyError("b"))
            self.assertEqual(outcome(lambda: dict(b)), ("KeyError", "'b'", "NoneType"))
            self.assertEqual(outcome(lambda: {**b}), ("KeyError", "'b'", "NoneType"))
            name, message, _ = outcome(lambda: kw(**b))
            self.assertEqual(name, "TypeError")
            self.assertTrue(
                message.endswith("got multiple values for keyword argument 'b'"), message
            )

    def test_a_stop_iteration_inside_a_view(self):
        for _ in range(ROUNDS):
            b = Fails(StopIteration("s"))
            for f in (lambda: dict(b), lambda: {**b}, lambda: kw(**b)):
                self.assertEqual(outcome(f), ("StopIteration", "s", "NoneType"))
            # The views' iterators are generators: PEP 479 applies.
            wrapped = ("RuntimeError", "generator raised StopIteration", "StopIteration")
            for f in (
                lambda: list(b.values()),
                lambda: list(b.items()),
                lambda: [v for v in b.values()],
                lambda: sorted(b.items()),
            ):
                self.assertEqual(outcome(f), wrapped)


class ChangedByHand(unittest.TestCase):
    def test_a_patched_view_is_used_as_patched(self):
        m = Wraps({"a": 1, "b": 2})
        for _ in range(ROUNDS):
            before = (list(m.keys()), dict(m))
        original = abc.KeysView.__iter__

        def shouting(self):
            for k in self._mapping:
                yield k.upper()

        abc.KeysView.__iter__ = shouting
        try:
            self.assertEqual(list(m.keys()), ["A", "B"])
            self.assertEqual(sorted(m.keys()), ["A", "B"])
            self.assertEqual(outcome(lambda: dict(m)), ("KeyError", "'A'", "NoneType"))
            self.assertEqual(outcome(lambda: {**m}), ("KeyError", "'A'", "NoneType"))
        finally:
            abc.KeysView.__iter__ = original
        self.assertEqual((list(m.keys()), dict(m)), before)
        self.assertEqual(before, (["a", "b"], {"a": 1, "b": 2}))

    def test_the_dict_changes_under_a_view(self):
        for _ in range(ROUNDS):
            m = Wraps(BASE)

            def grow():
                for _ in m.keys():
                    m["new"] = 1

            name, message, _ = outcome(grow)
            self.assertEqual(
                (name, message), ("RuntimeError", "dictionary changed size during iteration")
            )


def frames(e):
    return [f.name for f in traceback.extract_tb(e.__traceback__)]


def raised(f):
    try:
        f()
    except Exception as e:
        return type(e).__name__, str(e), frames(e)[1:]
    return None


class TwoDicts(Wraps):
    """Iterates one dict and reads another."""

    def __init__(self, d):
        super().__init__(d)
        self._other = {k: v * 10 for k, v in d.items()}

    def __getitem__(self, k):
        return self._other[k]


class MissesOne(Wraps):
    def __init__(self, d):
        super().__init__(d)
        self._other = dict(d)
        del self._other["k3"]

    def __getitem__(self, k):
        return self._other[k]


class Backwards(Wraps):
    def __iter__(self):
        return reversed(self._d)


class RaisesAtOne(Wraps):
    def __getitem__(self, k):
        if k == "k3":
            raise ValueError("three")
        return self._d[k]


class BrokenIter(Wraps):
    def __iter__(self):
        raise ValueError("iter")


class Doubling(UserDict):
    def __getitem__(self, k):
        return super().__getitem__(k) * 2


class WithMissing(UserDict):
    def __missing__(self, k):
        return "missing"


class SortedKeys(UserDict):
    def __iter__(self):
        return iter(sorted(self.data, reverse=True))


class NotJustAWrapper(unittest.TestCase):
    """Mappings that do more than wrap one dict keep the whole protocol."""

    def test_another_dict_behind_getitem(self):
        want = {k: v * 10 for k, v in BASE.items()}
        for _ in range(ROUNDS):
            m = TwoDicts(BASE)
            self.assertEqual((dict(m), {**m}), (want, want))
            self.assertEqual(list(m.values()), list(want.values()))
            self.assertEqual(list(m.items()), list(want.items()))
            b = Backwards(BASE)
            self.assertEqual(list(dict(b)), list(BASE)[::-1])
            self.assertEqual(list(b.keys()), list(BASE)[::-1])
            self.assertEqual(list(b.values()), list(BASE.values())[::-1])

    def test_an_error_keeps_every_frame(self):
        for _ in range(ROUNDS):
            m = MissesOne(BASE)
            self.assertEqual(
                raised(lambda: dict(m)), ("KeyError", "'k3'", ["<lambda>", "__getitem__"])
            )
            self.assertEqual(
                raised(lambda: {**m}), ("KeyError", "'k3'", ["<lambda>", "__getitem__"])
            )
            # A view's read happens inside the view's own generator.
            self.assertEqual(
                raised(lambda: list(m.values())),
                ("KeyError", "'k3'", ["<lambda>", "__iter__", "__getitem__"]),
            )
            r = RaisesAtOne(BASE)
            self.assertEqual(
                raised(lambda: sorted(r.items())),
                ("ValueError", "three", ["<lambda>", "__iter__", "__getitem__"]),
            )
            b = BrokenIter(BASE)
            self.assertEqual(
                raised(lambda: dict(b)), ("ValueError", "iter", ["<lambda>", "__iter__", "__iter__"])
            )
            self.assertEqual(
                raised(lambda: list(b.values())),
                ("ValueError", "iter", ["<lambda>", "__iter__", "__iter__"]),
            )

    def test_user_dict_subclasses(self):
        for _ in range(ROUNDS):
            self.assertEqual(dict(Doubling(BASE)), {k: v * 2 for k, v in BASE.items()})
            self.assertEqual(list(Doubling(BASE).values()), [v * 2 for v in BASE.values()])
            self.assertEqual(dict(WithMissing(BASE)), BASE)
            self.assertEqual(WithMissing(BASE)["nope"], "missing")
            s = SortedKeys(BASE)
            self.assertEqual(list(dict(s)), sorted(BASE, reverse=True))
            self.assertEqual(list(s.items()), sorted(BASE.items(), reverse=True))

    def test_the_wrapped_dict_is_read_as_it_is_now(self):
        for _ in range(ROUNDS):
            m = Wraps(BASE)
            first = dict(m)
            m["z"] = 26
            del m["k0"]
            self.assertEqual(first, BASE)
            self.assertEqual(dict(m), {**{k: v for k, v in BASE.items() if k != "k0"}, "z": 26})
            self.assertEqual(list(m.keys())[-1], "z")
            m._d = {"swapped": 1}
            self.assertEqual((dict(m), list(m.items())), ({"swapped": 1}, [("swapped", 1)]))
            # The copy is its own dict.
            copy = dict(m)
            copy["only in the copy"] = 1
            self.assertFalse("only in the copy" in m)
            u = UserDict(BASE)
            u.data = {"new": 1}
            self.assertEqual((dict(u), list(u.values())), ({"new": 1}, [1]))


class YieldFromADict(unittest.TestCase):
    def test_keys_views_and_ends(self):
        def deleg(d):
            yield from d

        def then(d):
            x = yield from d
            yield ("done", x)

        for _ in range(ROUNDS):
            d = dict(BASE)
            self.assertEqual(list(deleg(d)), list(d))
            self.assertEqual(list(deleg({})), [])
            self.assertEqual(list(then({"q": 1})), ["q", ("done", None)])
            self.assertEqual(list(deleg(d.items())), list(d.items()))
            self.assertEqual(list(deleg(d.values())), list(d.values()))
            self.assertEqual(list(deleg(reversed(d))), list(d)[::-1])
            self.assertEqual(list(deleg(OrderedDict(d))), list(d))
            g = deleg(d)
            first = next(g)
            d["k0"] = 99
            self.assertEqual([first, next(g)], ["k0", "k1"])
            self.assertEqual(g.send(None), "k2")
            g.close()
            self.assertEqual(list(g), [])

    def test_a_dict_that_grows_under_it(self):
        def deleg(d):
            yield from d

        for _ in range(ROUNDS):
            d = dict(BASE)
            g = deleg(d)
            next(g)
            d["zzz"] = 1
            with self.assertRaises(RuntimeError) as caught:
                next(g)
            self.assertEqual(
                str(caught.exception), "dictionary changed size during iteration"
            )


if __name__ == "__main__":
    unittest.main()
