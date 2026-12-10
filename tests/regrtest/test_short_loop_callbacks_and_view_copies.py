"""Callbacks with short loops, copies of dicts' and sets' contents.

A function whose loops run a few iterations a call keeps one compiled
body whoever calls it: a Python caller, `map`, `filter`, `sorted`'s
`key=`, `functools.reduce`, `re.sub`. `list(d)`, `tuple(d.values())`,
`list(d.items())` and `list(s)` copy an exact dict's, view's or set's
contents at the call; anything else (a subclass, a changed `__iter__`, a
view of a subclass's dict) must still iterate as it always did.
`Match.expand` parses its template once per pattern and template.
"""

import functools
import re
import string
import sys
import unittest
from collections import OrderedDict

N = 3000


def digits(n):
    """A short loop and a call in the body: never a leaf."""
    t = 0
    for c in str(n):
        t += int(c)
    return t


def count_up(n):
    i = t = 0
    while i < n:
        t += i
        i += 1
    return t


class Acc:
    def __init__(self):
        self.seen = []

    def note(self, x):
        for y in (x, x + 1):
            self.seen.append(y)
        return x * 2


class ShortLoopCallbacks(unittest.TestCase):
    def test_map_and_direct_agree(self):
        xs = [7, 19, 305, 4410]
        want = [digits(x) for x in xs]
        for _ in range(N):
            a = list(map(digits, xs))
            b = [digits(x) for x in xs]
        self.assertEqual(a, want)
        self.assertEqual(b, want)

    def test_sorted_min_max_keys(self):
        xs = [91, 7, 305, 4410, 12]
        for _ in range(N):
            s = sorted(xs, key=digits)
            lo = min(xs, key=digits)
            hi = max(xs, key=digits)
        self.assertEqual(s, [12, 7, 305, 4410, 91])
        self.assertEqual(lo, 12)
        self.assertEqual(hi, 91)

    def test_filter_and_reduce(self):
        xs = list(range(1, 9))
        for _ in range(N):
            f = list(filter(count_up, xs))
            r = functools.reduce(lambda a, b: a + count_up(b), xs, 0)
        self.assertEqual(f, [2, 3, 4, 5, 6, 7, 8])
        self.assertEqual(r, sum(count_up(x) for x in xs))

    def test_bound_method_callback_keeps_order(self):
        acc = Acc()
        for _ in range(N // 10):
            out = list(map(acc.note, (1, 2, 3)))
        self.assertEqual(out, [2, 4, 6])
        self.assertEqual(acc.seen[:6], [1, 2, 2, 3, 3, 4])
        self.assertEqual(len(acc.seen), 6 * (N // 10))

    def test_callback_that_raises_late(self):
        def f(x, state=[0]):
            for _ in (1, 2):
                state[0] += 1
            if state[0] > 4 * N:
                raise ValueError(x)
            return x

        seen = 0
        names = []
        try:
            for _ in range(N):
                for v in map(f, (5, 6, 7)):
                    seen += v
        except ValueError as e:
            self.assertEqual(e.args, (5,))
            tb = e.__traceback__
            while tb is not None:
                names.append(tb.tb_frame.f_code.co_name)
                tb = tb.tb_next
        self.assertEqual(names, ["test_callback_that_raises_late", "f"])
        self.assertEqual(seen, 18 * (2 * N // 3))

    def test_callback_sees_its_caller(self):
        def f(x):
            for _ in (1,):
                pass
            return sys._getframe(1).f_code.co_name

        def driver():
            return list(map(f, (1, 2)))

        for _ in range(N):
            got = driver()
        self.assertEqual(got, ["driver", "driver"])

    def test_recursive_short_loop(self):
        def walk(node):
            t = node[0]
            for child in node[1]:
                t += walk(child)
            return t

        tree = (1, [(2, [(4, [])]), (3, [])])
        for _ in range(N):
            a = walk(tree)
            b = sum(map(walk, tree[1]))
        self.assertEqual(a, 10)
        self.assertEqual(b, 9)

    def test_sub_with_function(self):
        pat = re.compile(r"\d+")

        def bump(m):
            t = 0
            for c in m.group():
                t += int(c)
            return str(t)

        for _ in range(N):
            s = pat.sub(bump, "a12 b345 c6")
        self.assertEqual(s, "a3 b12 c6")


class Loud(dict):
    def __iter__(self):
        return iter(sorted(dict.keys(self), reverse=True))


class LoudSet(set):
    def __iter__(self):
        return iter(sorted(set.__iter__(self), reverse=True))


class ViewCopies(unittest.TestCase):
    def test_dict_and_views(self):
        d = {"b": 2, "a": 1, "c": [3]}
        for _ in range(N):
            ks = list(d)
            ks2 = list(d.keys())
            vs = list(d.values())
            its = list(d.items())
            tk = tuple(d)
            tv = tuple(d.values())
            ti = tuple(d.items())
        self.assertEqual(ks, ["b", "a", "c"])
        self.assertEqual(ks2, ks)
        self.assertEqual(vs, [2, 1, [3]])
        self.assertIs(vs[2], d["c"])
        self.assertEqual(its, [("b", 2), ("a", 1), ("c", [3])])
        self.assertIs(its[2][1], d["c"])
        self.assertEqual(tk, ("b", "a", "c"))
        self.assertEqual(tv, (2, 1, [3]))
        self.assertEqual(ti, tuple(its))
        self.assertIs(type(ks), list)
        self.assertIs(type(ti), tuple)

    def test_copies_are_fresh(self):
        d = {1: "x"}
        for _ in range(N):
            a = list(d)
            b = list(d)
            a.append(2)
        self.assertEqual(b, [1])
        self.assertIsNot(a, b)
        self.assertEqual(d, {1: "x"})

    def test_empty(self):
        d, s = {}, set()
        for _ in range(N):
            got = (list(d), tuple(d), list(d.items()), tuple(d.values()), list(s), tuple(s))
        self.assertEqual(got, ([], (), [], (), [], ()))
        self.assertIs(got[1], ())

    def test_sets(self):
        s = {3}
        fs = frozenset(["k"])
        for _ in range(N):
            a = list(s)
            b = tuple(s)
            c = list(fs)
            e = tuple(fs)
        self.assertEqual((a, b, c, e), ([3], (3,), ["k"], ("k",)))
        big = set(range(50))
        for _ in range(N // 10):
            xs = list(big)
            ts = tuple(big)
        self.assertEqual(sorted(xs), list(range(50)))
        self.assertEqual(list(ts), xs)

    def test_grows_between_copies(self):
        d = {}
        sizes = []
        for i in range(N):
            d[i % 7] = i
            sizes.append(len(list(d)) + len(tuple(d.values())) + len(list(d.items())))
        self.assertEqual(sizes[:8], [3, 6, 9, 12, 15, 18, 21, 21])
        self.assertEqual(list(d), list(range(7)))

    def test_subclasses_iterate_their_own_way(self):
        d = Loud(a=1, b=2, c=3)
        s = LoudSet([1, 2, 3])
        od = OrderedDict([("x", 1), ("y", 2)])
        od.move_to_end("x")
        for _ in range(N):
            a = list(d)
            b = tuple(d)
            c = list(s)
            e = list(od)
            f = list(od.items())
            g = list(d.values())
        self.assertEqual(a, ["c", "b", "a"])
        self.assertEqual(b, ("c", "b", "a"))
        self.assertEqual(c, [3, 2, 1])
        self.assertEqual(e, ["y", "x"])
        self.assertEqual(f, [("y", 2), ("x", 1)])
        self.assertEqual(g, [1, 2, 3])

    def test_mixed_sites(self):
        srcs = [{"a": 1}, {"a": 1}.items(), {5}, frozenset([6]), [7], (8,), "9", range(2),
                Loud(z=1), iter([3])]
        want = [["a"], [("a", 1)], [5], [6], [7], [8], ["9"], [0, 1], ["z"], [3]]
        for _ in range(N // 10):
            got = []
            for src in srcs[:9]:
                got.append(list(src))
            tups = [tuple(src) for src in srcs[:9]]
        self.assertEqual(got, want[:9])
        self.assertEqual(tups, [tuple(w) for w in want[:9]])
        self.assertEqual(list(srcs[9]), [3])

    def test_values_die_with_the_copy(self):
        class Probe:
            count = 0

            def __del__(self):
                Probe.count += 1

        for _ in range(200):
            d = {"p": Probe()}
            xs = list(d.values())
            t = tuple(d.items())
            del d
            self.assertEqual(Probe.count, _)
            del xs
            self.assertEqual(Probe.count, _)
            del t
            self.assertEqual(Probe.count, _ + 1)


class SameHash:
    """Keys that collide, so every insert compares."""

    compared = 0

    def __init__(self, v):
        self.v = v

    def __hash__(self):
        return 7

    def __eq__(self, other):
        SameHash.compared += 1
        return self.v == other.v


class Truthy:
    calls = 0

    def __init__(self, v):
        self.v = v

    def __bool__(self):
        Truthy.calls += 1
        return self.v


class StarsAndFolds(unittest.TestCase):
    def test_star_unpacking(self):
        d = {"b": 2, "a": 1}
        s = {5}
        fs = frozenset([6])
        for _ in range(N):
            got = (
                [*d],
                (*d,),
                {*d},
                [*d.values()],
                [*d.items()],
                (*d.values(),),
                (*d.items(),),
                {*d.values()},
                {*d.items()},
                [*s],
                (*s,),
                [*fs],
                (*fs,),
                [0, *d, 9],
                (0, *d),
                [*d, *d.values()],
                {*d, *s},
            )
        self.assertEqual(
            got,
            (
                ["b", "a"],
                ("b", "a"),
                {"a", "b"},
                [2, 1],
                [("b", 2), ("a", 1)],
                (2, 1),
                (("b", 2), ("a", 1)),
                {1, 2},
                {("a", 1), ("b", 2)},
                [5],
                (5,),
                [6],
                (6,),
                [0, "b", "a", 9],
                (0, "b", "a"),
                ["b", "a", 2, 1],
                {"a", "b", 5},
            ),
        )
        self.assertEqual([type(x) for x in got[:3]], [list, tuple, set])

    def test_star_unhashable_values(self):
        d = {"a": [1]}
        for _ in range(50):
            with self.assertRaises(TypeError):
                {*d.values()}
            with self.assertRaises(TypeError):
                set(d.values())
            with self.assertRaises(TypeError):
                frozenset(d.items())

    def test_sets_from_dicts(self):
        d = {"b": 2, "a": 1, "c": 1}
        for _ in range(N):
            got = (
                set(d),
                frozenset(d),
                set(d.keys()),
                set(d.values()),
                frozenset(d.values()),
                set(d.items()),
                set({}),
                frozenset({}.values()),
            )
        self.assertEqual(
            got,
            (
                {"a", "b", "c"},
                frozenset("abc"),
                {"a", "b", "c"},
                {1, 2},
                frozenset([1, 2]),
                {("a", 1), ("b", 2), ("c", 1)},
                set(),
                frozenset(),
            ),
        )
        self.assertIs(type(got[0]), set)
        self.assertIs(type(got[1]), frozenset)
        got[0].add("z")
        self.assertNotIn("z", d)

    def test_sets_from_colliding_keys(self):
        keys = [SameHash(i) for i in range(4)]
        d = dict.fromkeys(keys, 0)
        SameHash.compared = 0
        for _ in range(100):
            s = set(d)
            t = {*d}
            u = set(d.values())
        self.assertEqual(len(s), 4)
        self.assertEqual(len(t), 4)
        self.assertEqual(u, {0})
        self.assertGreater(SameHash.compared, 0)
        self.assertTrue(all(k in s for k in keys))

    def test_any_all(self):
        d = {"a": 1, "": 0}
        ok = {"a": 1, "b": 2.5, "c": "x", "d": True}
        for _ in range(N):
            got = (
                any(d), all(d), any(d.values()), all(d.values()),
                any(d.items()), all(d.items()), any(d.keys()), all(d.keys()),
                all(ok), all(ok.values()), any(ok.values()),
                any({}), all({}), any({}.values()), all({}.items()), any({}.items()),
                any({0}), all({0}), any(frozenset([3])), all(frozenset()),
            )
        self.assertEqual(
            got,
            (
                True, False, True, False,
                True, True, True, False,
                True, True, True,
                False, True, False, True, False,
                False, False, True, True,
            ),
        )

    def test_any_all_with_truth_methods(self):
        d = {"a": 1, "b": Truthy(False), "c": Truthy(True), "d": Truthy(True)}
        Truthy.calls = 0
        for _ in range(100):
            a = any(d.values())
        self.assertIs(a, True)
        self.assertEqual(Truthy.calls, 0)
        d = {"a": 0, "b": Truthy(False), "c": Truthy(True), "d": Truthy(True)}
        for _ in range(100):
            a = any(d.values())
            b = all(d.values())
        self.assertIs(a, True)
        self.assertIs(b, False)
        self.assertEqual(Truthy.calls, 200)

    def test_truth_that_changes_the_dict(self):
        d = {}

        class Grow:
            def __bool__(self):
                d[len(d)] = 0
                return False

        d["g"] = Grow()
        d["h"] = 0
        with self.assertRaises(RuntimeError):
            any(d.values())

    def test_join(self):
        d = {"b": "2", "a": "1"}
        for _ in range(N):
            got = (
                ",".join(d),
                "".join(d.values()),
                "-".join(d.keys()),
                "+".join({"only"}),
                " ".join(frozenset(["one"])),
                ",".join({}),
                "".join({}.values()),
            )
        self.assertEqual(got, ("b,a", "21", "b-a", "only", "one", "", ""))

    def test_join_rejects_other_items(self):
        d = {"a": 1}
        for _ in range(50):
            with self.assertRaises(TypeError) as cm:
                ",".join(d.values())
            with self.assertRaises(TypeError):
                ",".join(d.items())
            with self.assertRaises(TypeError):
                ",".join({1: "x"})
        self.assertIn("sequence item 0", str(cm.exception))

    def test_subclasses_keep_their_iteration(self):
        d = Loud(a="1", b="2", c="")
        s = LoudSet(["x", "y"])
        for _ in range(N // 10):
            got = ([*d], (*d,), set(d) == {"a", "b", "c"}, ",".join(d), any(d), all(d.values()),
                   [*s], ",".join(s), [*d.values()])
        self.assertEqual(
            got,
            (["c", "b", "a"], ("c", "b", "a"), True, "c,b,a", True, False,
             ["y", "x"], "y,x", ["1", "2", ""]),
        )


class ExpandTemplates(unittest.TestCase):
    def test_expand_forms(self):
        pat = re.compile(r"(?P<k>\w+)=(?P<v>\w+)")
        m = pat.search("  limit=20;")
        for _ in range(N):
            a = m.expand(r"\1:\2")
            b = m.expand(r"\g<k>-\g<v>")
            c = m.expand("plain")
            e = m.expand(r"\g<2>\n")
        self.assertEqual((a, b, c, e), ("limit:20", "limit-20", "plain", "20\n"))

    def test_expand_bytes_and_missing_group(self):
        m = re.search(rb"(a)(x)?", b"ab")
        for _ in range(N):
            a = m.expand(rb"<\1|\2>")
        self.assertEqual(a, b"<a|>")

    def test_same_template_two_patterns(self):
        m1 = re.search(r"(a)(b)", "ab")
        m2 = re.search(r"(?P<x>b)", "ab")
        for _ in range(N):
            a = m1.expand(r"\2\1")
            with self.assertRaises((re.error, IndexError)):
                m2.expand(r"\2\1")
            b = m2.expand(r"\g<x>!")
        self.assertEqual((a, b), ("ba", "b!"))

    def test_bad_template_raises_each_time(self):
        m = re.search(r"(a)", "a")
        for _ in range(50):
            with self.assertRaises((re.error, IndexError)):
                m.expand(r"\g<nope>")

    def test_template_substitute(self):
        t = string.Template("$who likes ${what}$$")
        for _ in range(N):
            a = t.substitute(who="tim", what="pie")
            b = t.safe_substitute(who="tim")
        self.assertEqual(a, "tim likes pie$")
        self.assertEqual(b, "tim likes ${what}$")


if __name__ == "__main__":
    unittest.main()
