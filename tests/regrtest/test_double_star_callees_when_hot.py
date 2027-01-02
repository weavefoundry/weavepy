"""Calls of functions that take `**kwargs` (and `*args`), once the code
is hot: positional and keyword calls bind as a first call does, every
call gets a dictionary of its own (one a callee kept is never seen
again), keywords keep their call order, what a call's dictionary held
dies when the call returns, and a call that can't bind raises the same
`TypeError` each time."""
import unittest

SIZES = (2, 300, 20000)
LOG = []


class Noted:
    def __init__(self, name):
        self.name = name

    def __del__(self):
        LOG.append(self.name)


def collect(a, *args, **kw):
    return a, args, kw


def only_kw(**kw):
    return kw


def with_defaults(a, b=2, c=3, **kw):
    return a, b, c, kw


def plain_defaults(a, b=2, c=3):
    return a, b, c


def ignores(a, **kw):
    t = [a]
    for x in t:
        pass
    return t


def counts(a, **kw):
    return a + len(kw)


def reads(a, **kw):
    return kw.get("k", a)


def keeps(store, **kw):
    store.append(kw)


def changes(**kw):
    kw["x"] = 1
    del kw["x"]
    return len(kw)


def rebinds(a, **kw):
    kw = {"own": a}
    return kw


def captures(**kw):
    return lambda: kw


def yields(**kw):
    yield kw
    yield len(kw)


def holds_cell(a, **kw):
    return (lambda: a + len(kw))()


def makes_garbage(a, **kw):
    b = Noted("local")
    return len(kw)


def descends(n, **kw):
    if n == 0:
        return sorted(kw)
    return descends(n - 1, **{"k%d" % n: n})


def forwards(*args, **kw):
    return collect(*args, **kw)


def forwards_twice(*args, **kw):
    return forwards(*args, **kw)


class Host:
    def __init__(self, base):
        self.base = base

    def method(self, a, *args, **kw):
        return self.base + a, args, kw

    @classmethod
    def made(cls, a, **kw):
        return cls.__name__, a, kw

    @staticmethod
    def free(a, **kw):
        return a, kw

    def passes(self, *args, **kw):
        return self.method(*args, **kw)


def closure_over(t):
    def inner(a, b=t, **kw):
        return a + t, b, kw

    return inner


class Binding(unittest.TestCase):
    def test_positional_calls_get_an_empty_dictionary(self):
        for n in SIZES:
            out = None
            for i in range(n):
                out = (collect(i), collect(i, "x"), collect(i, [i], (i,)))
            last = n - 1
            self.assertEqual(
                out,
                (
                    (last, (), {}),
                    (last, ("x",), {}),
                    (last, ([last], (last,)), {}),
                ),
            )
            self.assertIs(type(out[0][2]), dict)

    def test_keywords_go_to_parameters_or_the_dictionary(self):
        for n in SIZES:
            out = None
            for i in range(n):
                out = (
                    collect(i, k=i),
                    collect(i, "p", k=[i], j="s"),
                    collect(a=i, z=1),
                    collect(z=1, a=i, y=2),
                    only_kw(v=str(i)),
                    only_kw(),
                )
            last = n - 1
            self.assertEqual(
                out,
                (
                    (last, (), {"k": last}),
                    (last, ("p",), {"k": [last], "j": "s"}),
                    (last, (), {"z": 1}),
                    (last, (), {"z": 1, "y": 2}),
                    {"v": str(last)},
                    {},
                ),
            )

    def test_keywords_keep_their_call_order(self):
        for n in SIZES:
            out = None
            for i in range(n):
                out = (
                    list(only_kw(b=1, a=2, c=3)),
                    list(collect(i, z=0, y=1, x=2)[2]),
                    list(with_defaults(i, q=1, c=5, p=2)[3]),
                )
            self.assertEqual(out, (["b", "a", "c"], ["z", "y", "x"], ["q", "p"]))

    def test_defaults_fill_what_no_argument_names(self):
        for n in SIZES:
            out = None
            for i in range(n):
                out = (
                    with_defaults(i),
                    with_defaults(i, c=9),
                    with_defaults(i, c=9, b=8),
                    with_defaults(i, 7, z=1, c=4, y=2),
                    with_defaults(c=1, a=i),
                    with_defaults(i, 5, 6),
                    plain_defaults(i, c=9),
                    plain_defaults(c=1, b=5, a=i),
                )
            last = n - 1
            self.assertEqual(
                out,
                (
                    (last, 2, 3, {}),
                    (last, 2, 9, {}),
                    (last, 8, 9, {}),
                    (last, 7, 4, {"z": 1, "y": 2}),
                    (last, 2, 1, {}),
                    (last, 5, 6, {}),
                    (last, 2, 9),
                    (last, 5, 1),
                ),
            )

    def test_bodies_that_use_or_ignore_the_dictionary(self):
        for n in SIZES:
            t = 0
            out = None
            for i in range(n):
                t += counts(i) + counts(i, k=1) + counts(i, k=1, j=2)
                out = (ignores(i), ignores(i, k=1), reads(i), reads(i, k="v"), reads(i, j=0))
            last = n - 1
            self.assertEqual(t, 3 * sum(range(n)) + 3 * n)
            self.assertEqual(out, ([last], [last], last, "v", last))

    def test_methods_and_closures(self):
        host = Host(100)
        inner = closure_over(7)
        for n in SIZES:
            out = None
            for i in range(n):
                out = (
                    host.method(i),
                    host.method(i, 1, k=2),
                    Host.made(i, k=1),
                    host.made(i),
                    Host.free(i, k=1),
                    host.passes(i, 2, k=3),
                    inner(i),
                    inner(i, k=1),
                    inner(i, b=0, k=1),
                    holds_cell(i, x=1, y=2),
                )
            last = n - 1
            self.assertEqual(
                out,
                (
                    (100 + last, (), {}),
                    (100 + last, (1,), {"k": 2}),
                    ("Host", last, {"k": 1}),
                    ("Host", last, {}),
                    (last, {"k": 1}),
                    (100 + last, (2,), {"k": 3}),
                    (last + 7, 7, {}),
                    (last + 7, 7, {"k": 1}),
                    (last + 7, 0, {"k": 1}),
                    last + 2,
                ),
            )

    def test_forwarding_wrappers(self):
        for n in SIZES:
            out = None
            for i in range(n):
                out = (
                    forwards(i),
                    forwards(i, 1, k=2),
                    forwards(a=i, k=2),
                    forwards_twice(i, 1),
                    forwards_twice(i, k=[i]),
                )
            last = n - 1
            self.assertEqual(
                out,
                (
                    (last, (), {}),
                    (last, (1,), {"k": 2}),
                    (last, (), {"k": 2}),
                    (last, (1,), {}),
                    (last, (), {"k": [last]}),
                ),
            )

    def test_one_site_several_callees(self):
        callees = [collect, with_defaults, counts, reads, Host(1).method]
        for n in SIZES:
            out = []
            for i in range(n):
                f = callees[i % len(callees)]
                r = f(i, k=1)
                if i >= n - len(callees):
                    out.append(r)
            if n < len(callees):
                continue
            want = []
            for i in range(n - len(callees), n):
                want.append(
                    [
                        (i, (), {"k": 1}),
                        (i, 2, 3, {"k": 1}),
                        i + 1,
                        1,
                        (i + 1, (), {"k": 1}),
                    ][i % len(callees)]
                )
            self.assertEqual(out, want)

    def test_functions_that_share_code_keep_their_own_defaults(self):
        made = [closure_over(t) for t in (1, 2, 3)]
        for n in SIZES:
            out = []
            for i in range(n):
                f = made[i % 3]
                out = [f(i), f(i, k=1), out[:1]]
            last = n - 1
            t = last % 3 + 1
            self.assertEqual(out[:2], [(last + t, t, {}), (last + t, t, {"k": 1})])

    def test_replaced_defaults_are_used(self):
        def f(a, b=2, **kw):
            return a, b, kw

        for n in SIZES:
            f.__defaults__ = (2,)
            out = None
            for i in range(n):
                if i == n // 2:
                    f.__defaults__ = ("new",)
                out = (f(i), f(i, k=1))
            self.assertEqual(out, ((n - 1, "new", {}), (n - 1, "new", {"k": 1})))


class Dictionaries(unittest.TestCase):
    def test_a_kept_dictionary_is_never_handed_out_again(self):
        for n in SIZES:
            store = []
            for i in range(n):
                keeps(store, v=i)
                keeps(store)
                ignores(i)
                ignores(i, k=1)
            self.assertEqual(len(store), 2 * n)
            self.assertEqual(len({id(d) for d in store}), 2 * n)
            for i in range(n):
                self.assertEqual(store[2 * i], {"v": i})
                self.assertEqual(store[2 * i + 1], {})
            store[1]["w"] = 1
            if n > 1:
                self.assertEqual(store[3], {})
            self.assertEqual(only_kw(), {})

    def test_a_returned_dictionary_is_the_callers(self):
        for n in SIZES:
            seen = []
            for i in range(n):
                d = only_kw(v=i)
                d["extra"] = i
                e = only_kw()
                e[i] = i
                if i >= n - 2:
                    seen.append((d, e))
            for k, (d, e) in enumerate(seen):
                i = n - len(seen) + k
                self.assertEqual(d, {"v": i, "extra": i})
                self.assertEqual(e, {i: i})
            self.assertEqual(only_kw(), {})

    def test_a_dictionary_changed_and_emptied_starts_empty_next_time(self):
        for n in SIZES:
            t = 0
            for i in range(n):
                t += changes() + changes(q=i) + len(only_kw())
            self.assertEqual(t, n)

    def test_rebinding_the_parameter(self):
        for n in SIZES:
            out = None
            for i in range(n):
                out = (rebinds(i), rebinds(i, k=1), only_kw())
            self.assertEqual(out, ({"own": n - 1}, {"own": n - 1}, {}))

    def test_closures_and_generators_keep_theirs(self):
        for n in SIZES:
            fns, gens = [], []
            for i in range(n):
                f = captures(v=i)
                g = yields(v=i)
                if i >= n - 2:
                    fns.append(f)
                    gens.append(g)
                ignores(i, k=1)
            for k, (f, g) in enumerate(zip(fns, gens)):
                i = n - len(fns) + k
                self.assertEqual(f(), {"v": i})
                self.assertEqual(list(g), [{"v": i}, 1])

    def test_many_keywords_then_few(self):
        for n in SIZES:
            out = None
            for i in range(n):
                big = only_kw(
                    a=1, b=2, c=3, d=4, e=5, f=6, g=7, h=8, i=9, j=10,
                    k=11, l=12, m=13, n=14, o=15, p=16, q=17, r=18, s=19, t=20,
                )
                out = (len(big), sum(big.values()), only_kw(z=i), only_kw())
            self.assertEqual(out, (20, 210, {"z": n - 1}, {}))

    def test_recursion_through_keywords(self):
        for n in SIZES:
            out = None
            for i in range(min(n, 2000)):
                out = descends(3, start=i)
            self.assertEqual(out, ["k1"])


class Lifetimes(unittest.TestCase):
    def test_a_keyword_value_dies_with_its_call(self):
        for n in SIZES:
            del LOG[:]
            for i in range(n):
                counts(i, v=Noted(i))
                self.assertEqual(len(LOG), i + 1)
            self.assertEqual(LOG, list(range(n)))

    def test_a_kept_value_outlives_its_call(self):
        for n in SIZES:
            del LOG[:]
            store = []
            for i in range(n):
                keeps(store, v=Noted(i))
            self.assertEqual(LOG, [])
            del store[:]
            self.assertEqual(sorted(LOG), list(range(n)))

    def test_locals_die_before_the_dictionary_and_it_before_the_arguments(self):
        for n in SIZES:
            order = None
            for i in range(n):
                del LOG[:]
                makes_garbage(Noted("argument"), k=Noted("keyword"))
                order = list(LOG)
            self.assertEqual(sorted(order), ["argument", "keyword", "local"])
            first = order
            del LOG[:]
            makes_garbage(Noted("argument"), k=Noted("keyword"))
            self.assertEqual(LOG, first)


class Errors(unittest.TestCase):
    def raised(self, n, call):
        out = None
        for _ in range(n):
            try:
                call()
            except TypeError as e:
                out = str(e)
            else:
                out = None
        return out

    def test_a_missing_argument(self):
        for n in SIZES:
            self.assertEqual(
                self.raised(n, lambda: with_defaults(b=1)),
                "with_defaults() missing 1 required positional argument: 'a'",
            )
            self.assertEqual(
                self.raised(n, lambda: collect(k=1)),
                "collect() missing 1 required positional argument: 'a'",
            )

    def test_an_argument_given_twice(self):
        for n in SIZES:
            self.assertEqual(
                self.raised(n, lambda: with_defaults(1, a=2)),
                "with_defaults() got multiple values for argument 'a'",
            )
            self.assertEqual(
                self.raised(n, lambda: with_defaults(1, 2, b=3)),
                "with_defaults() got multiple values for argument 'b'",
            )

    def test_too_many_arguments_or_an_unknown_keyword(self):
        for n in SIZES:
            self.assertEqual(
                self.raised(n, lambda: with_defaults(1, 2, 3, 4)),
                "with_defaults() takes from 1 to 3 positional arguments but 4 were given",
            )
            self.assertEqual(
                self.raised(n, lambda: plain_defaults(1, z=2)),
                "plain_defaults() got an unexpected keyword argument 'z'",
            )
            self.assertEqual(
                self.raised(n, lambda: only_kw(1)),
                "only_kw() takes 0 positional arguments but 1 was given",
            )

    def test_good_calls_between_bad_ones(self):
        for n in SIZES:
            out = []
            for i in range(n):
                try:
                    r = with_defaults(i, k=1) if i % 3 else with_defaults(i, a=1)
                except TypeError:
                    r = "error"
                if i >= n - 3:
                    out.append(r)
            want = []
            for i in range(max(n - 3, 0), n):
                want.append((i, 2, 3, {"k": 1}) if i % 3 else "error")
            self.assertEqual(out, want)


if __name__ == "__main__":
    unittest.main()
