"""`for k, g in groupby(...)` in warm code, where the loop takes each key
and group without the pair's tuple: groups read whole, in part or not
at all, a group kept past the next step (which empties it), key
functions, keys compared by a Python `__eq__`, and errors."""
import itertools
import operator
import unittest

ROUNDS = 2000


def warm(check, *args):
    """`check`'s answers over a warm loop, which must all agree."""
    seen = None
    for _ in range(ROUNDS):
        got = check(*args)
        if seen is None:
            seen = got
        else:
            assert got == seen, (got, seen)
    return seen


class Pairs(unittest.TestCase):
    def test_keys_only(self):
        def keys(data):
            out = []
            for k, g in itertools.groupby(data):
                out.append(k)
            return out
        self.assertEqual(warm(keys, "aaabbbccd"), ["a", "b", "c", "d"])
        self.assertEqual(warm(keys, [1, 1, 2, 1]), [1, 2, 1])
        self.assertEqual(warm(keys, ""), [])
        self.assertEqual(warm(keys, (None, None, 0)), [None, 0])

    def test_whole_and_partial_groups(self):
        def whole(data):
            return [(k, list(g)) for k, g in itertools.groupby(data)]
        self.assertEqual(warm(whole, "aabccc"),
                         [("a", ["a", "a"]), ("b", ["b"]), ("c", ["c"] * 3)])

        def first_only(data):
            out = []
            for k, g in itertools.groupby(data):
                out.append((k, next(g)))
            return out
        self.assertEqual(warm(first_only, [3, 3, 3, 4, 4, 5]),
                         [(3, 3), (4, 4), (5, 5)])

    def test_a_kept_group_is_emptied_by_the_next_step(self):
        def kept(data):
            groups = []
            for k, g in itertools.groupby(data):
                groups.append(g)
            return [list(g) for g in groups]
        self.assertEqual(warm(kept, "aabb"), [[], []])

        def last_survives(data):
            groups = [g for k, g in itertools.groupby(data)]
            return list(groups[-1])
        self.assertEqual(warm(last_survives, "aabbb"), [])

    def test_key_functions(self):
        rows = [("x", 1), ("x", 2), ("y", 3), ("x", 4)]

        def by_first(rows):
            return [(k, [r[1] for r in g])
                    for k, g in itertools.groupby(rows, key=operator.itemgetter(0))]
        self.assertEqual(warm(by_first, rows),
                         [("x", [1, 2]), ("y", [3]), ("x", [4])])

        def by_parity(xs):
            return [(k, len(list(g)))
                    for k, g in itertools.groupby(xs, lambda x: x % 2)]
        self.assertEqual(warm(by_parity, [1, 3, 2, 4, 6, 5]),
                         [(1, 2), (0, 3), (1, 1)])

    def test_keys_with_a_python_eq(self):
        calls = []

        class Key:
            def __init__(self, v):
                self.v = v

            def __eq__(self, other):
                calls.append(1)
                return self.v // 10 == other.v // 10

            __hash__ = None

        data = [Key(1), Key(5), Key(12), Key(30), Key(31)]

        def groups(data):
            return [[x.v for x in g] for k, g in itertools.groupby(data)]
        self.assertEqual(warm(groups, data), [[1, 5], [12], [30, 31]])
        self.assertTrue(calls)

    def test_mixed_key_types(self):
        def keys(data):
            return [k for k, g in itertools.groupby(data)]
        self.assertEqual(warm(keys, [1, 1.0, True, "1", b"1", (1,), (1,)]),
                         [1, "1", b"1", (1,)])

    def test_a_raising_key_function(self):
        def bad(x):
            if x == 3:
                raise ValueError(x)
            return x

        def run(xs):
            out = []
            try:
                for k, g in itertools.groupby(xs, bad):
                    out.append(k)
            except ValueError as e:
                out.append(("raised", e.args[0]))
            return out
        self.assertEqual(warm(run, [1, 1, 2, 3, 4]), [1, 2, ("raised", 3)])

    def test_a_raising_source(self):
        def source():
            yield "a"
            yield "a"
            yield "b"
            raise KeyError("stop")

        def run():
            out = []
            try:
                for k, g in itertools.groupby(source()):
                    out.append(k)
            except KeyError:
                out.append("raised")
            return out
        self.assertEqual(warm(run), ["a", "b", "raised"])

    def test_nested_loops_and_break(self):
        def run(data):
            out = []
            for k, g in itertools.groupby(data):
                for x in g:
                    out.append(x)
                    break
                if k == "c":
                    break
            return out
        self.assertEqual(warm(run, "aabbbccdd"), ["a", "b", "c"])


if __name__ == "__main__":
    unittest.main()
