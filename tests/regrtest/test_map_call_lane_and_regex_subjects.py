"""Compiled `for x in map(f, xs)` loops whose callback runs code, regular
expression matches over str subclass instances, and greedy repeats whose body
is one character test after lookaheads.

The loops run hot enough for compiled code to step the adapter and call the
callback directly. A `StopIteration` the callback raises ends the loop, as
CPython's `map` exhaustion does; any other exception propagates with the
item consumed.
"""

import re
import unittest


HOT = 300


class Box:
    def __init__(self, k):
        self.k = k
        self.n = 0

    def scale(self, x):
        self.n += 1
        y = [x, self.k]
        return y[0] * y[1]


def bump(x):
    y = [x]
    return y[0] + 1


def stop_at_seven(x):
    if x == 7:
        raise StopIteration
    y = [x]
    return y[0] + 1


def fail_at_five(x):
    if x == 5:
        raise ValueError("five")
    y = [x]
    return y[0]


class Fin:
    count = 0

    def __del__(self):
        Fin.count += 1


calls = []


def stop_with_garbage(x):
    calls.append(x)
    if x == 4:
        f = Fin()
        del f
        raise StopIteration
    y = [x]
    return y[0]


garbage = []


def stop_dropping_garbage(x):
    calls.append(x)
    if x == 3:
        garbage.pop()
        raise StopIteration
    y = [x]
    return y[0]


def gen_three():
    yield 1
    yield 2
    yield 3


class MapCallLaneTests(unittest.TestCase):
    def test_function_callback(self):
        for _ in range(HOT):
            total = 0
            for v in map(bump, [1, 2, 3, 4]):
                total += v
            self.assertEqual(total, 14)

    def test_bound_method_callback(self):
        b = Box(3)
        for _ in range(HOT):
            out = []
            for v in map(b.scale, (1, 2, 3)):
                out.append(v)
            self.assertEqual(out, [3, 6, 9])
        self.assertEqual(b.n, 3 * HOT)

    def test_stop_iteration_ends_loop(self):
        for _ in range(HOT):
            seen = []
            for v in map(stop_at_seven, list(range(10))):
                seen.append(v)
            else:
                seen.append("else")
            self.assertEqual(seen, [1, 2, 3, 4, 5, 6, 7, "else"])

    def test_stop_iteration_from_next(self):
        def take(x):
            y = [x]
            return next(src) + y[0]

        for _ in range(HOT):
            src = iter([10, 20])
            out = []
            for v in map(take, [1, 2, 3, 4]):
                out.append(v)
            self.assertEqual(out, [11, 22])

    def test_stop_iteration_from_generator(self):
        def take(x):
            y = [x]
            return next(g) * y[0]

        for _ in range(HOT):
            g = gen_three()
            out = list(v for v in map(take, [1, 1, 1, 1, 1]))
            self.assertEqual(out, [1, 2, 3])
            g = gen_three()
            out = []
            for v in map(take, [2, 2, 2, 2]):
                out.append(v)
            self.assertEqual(out, [2, 4, 6])

    def test_stop_iteration_with_finalizer_due(self):
        before = Fin.count
        del calls[:]
        for _ in range(HOT):
            out = []
            for v in map(stop_with_garbage, [1, 2, 3, 4, 5]):
                out.append(v)
            self.assertEqual(out, [1, 2, 3])
        self.assertEqual(Fin.count - before, HOT)
        self.assertEqual(len(calls), 4 * HOT)

    def test_stop_iteration_after_last_release(self):
        before = Fin.count
        del calls[:]
        for _ in range(HOT):
            garbage.append(Fin())
            out = []
            for v in map(stop_dropping_garbage, [1, 2, 3, 4]):
                out.append(v)
            self.assertEqual(out, [1, 2])
        self.assertEqual(Fin.count - before, HOT)
        self.assertEqual(len(calls), 3 * HOT)

    def test_other_exception_propagates(self):
        for _ in range(HOT):
            xs = [1, 2, 5, 6]
            it = iter(xs)
            m = map(fail_at_five, it)
            got = []
            with self.assertRaises(ValueError) as cm:
                for v in m:
                    got.append(v)
            self.assertEqual(str(cm.exception), "five")
            self.assertEqual(got, [1, 2])
            # The failing item is consumed; the map goes on after it.
            self.assertEqual(list(m), [6])

    def test_callback_steps_same_map(self):
        def peek(x):
            y = [x]
            return (y[0], next(m, None))

        for _ in range(HOT):
            m = map(peek, [1, 2, 3, 4, 5, 6])
            out = []
            for v in m:
                out.append(v)
            self.assertEqual(out, [(1, (2, (3, (4, (5, (6, None))))))])

    def test_callback_mutates_list(self):
        for _ in range(HOT):
            xs = [1, 2, 3]

            def grow(x):
                if len(xs) < 6:
                    xs.append(x * 10)
                y = [x]
                return y[0]

            self.assertEqual([v for v in map(grow, xs)], [1, 2, 3, 10, 20, 30])

    def test_break_and_reuse(self):
        for _ in range(HOT):
            m = map(bump, [1, 2, 3, 4, 5])
            for v in m:
                if v == 3:
                    break
            self.assertEqual(list(m), [4, 5, 6])

    def test_callback_returning_generator(self):
        def mk(x):
            y = [x]
            yield y[0]

        for _ in range(HOT):
            out = []
            for g in map(mk, [1, 2]):
                out.extend(g)
            self.assertEqual(out, [1, 2])

    def test_nested_map_loops(self):
        def inner_sum(x):
            t = 0
            for v in map(bump, [x, x]):
                t += v
            return t

        for _ in range(HOT):
            out = []
            for v in map(inner_sum, [1, 2, 3]):
                out.append(v)
            self.assertEqual(out, [4, 6, 8])

    def test_recursive_callback(self):
        def depth(x):
            if x <= 0:
                return 0
            for v in map(depth, [x - 1]):
                return v + 1
            return -1

        for _ in range(HOT // 10):
            self.assertEqual(depth(30), 30)


class Line(str):
    __slots__ = ("note",)


class Plain(str):
    pass


class LongLen(str):
    def __len__(self):
        return 1000


class StrSubclassMatchTests(unittest.TestCase):
    def test_search_match_fullmatch(self):
        p = re.compile(r"(\w+) = (\w+)")
        for cls in (Line, Plain):
            s = cls("  key = value  ")
            for _ in range(HOT):
                m = p.search(s)
                self.assertIs(m.string, s)
                self.assertEqual(m.group(1), "key")
                self.assertIs(type(m.group(0)), str)
                self.assertEqual(m.span(), (2, 13))
                self.assertIsNone(p.match(s))
                self.assertIsNotNone(p.match(s, 2))
                self.assertIsNone(p.fullmatch(s))
                self.assertIsNotNone(p.fullmatch(s, 2, 13))

    def test_full_group_is_exact_str(self):
        p = re.compile(r".*")
        s = Line("abc")
        for _ in range(HOT):
            m = p.match(s)
            g = m.group()
            self.assertEqual(g, "abc")
            self.assertIs(type(g), str)
            self.assertEqual(m.expand(r"<\g<0>>"), "<abc>")

    def test_overridden_len_is_ignored(self):
        p = re.compile(r"\S+$")
        s = LongLen("ab cd")
        for _ in range(HOT):
            m = p.search(s)
            self.assertEqual(m.group(), "cd")
            self.assertEqual(m.endpos, 5)

    def test_non_ascii_subject(self):
        p = re.compile(r"\w+")
        s = Line("  café 中文")
        for _ in range(HOT):
            self.assertEqual(p.search(s).group(), "café")
            self.assertEqual(p.search(s, 7).group(), "中文")

    def test_bytes_pattern_rejects_str_subclass(self):
        p = re.compile(rb"a")
        for _ in range(3):
            with self.assertRaises(TypeError):
                p.search(Line("a"))

    def test_no_match(self):
        p = re.compile(r"\d")
        for _ in range(HOT):
            self.assertIsNone(p.search(Line("abc")))


class LookaroundRepeatTests(unittest.TestCase):
    # Greedy repeats whose body is one character test after lookaheads.

    def test_option_line(self):
        p = re.compile(
            r"(?P<option>(?:(?!=|:)\S)*(?:\s+(?:(?!=|:)\S)+)*)"
            r"\s*(?P<vi>=|:)\s*(?P<value>.*)$"
        )
        for _ in range(HOT):
            m = p.match("key = value 1")
            self.assertEqual(m.group("option", "vi", "value"), ("key", "=", "value 1"))
            m = p.match("two words: x")
            self.assertEqual(m.group("option", "vi", "value"), ("two words", ":", "x"))
            self.assertIsNone(p.match("novalue"))

    def test_cases(self):
        cases = [
            (r"(?:(?!ab).)*", "xyabz", (0, 2)),
            (r"(?:(?!\d)\w)*\d", "abc1x", (0, 4)),
            (r"a(?:(?!b)[a-z]){2,4}c", "acdefc", (0, 6)),
            (r"a(?:(?!b)[a-z]){2,4}c", "acdc", (0, 4)),
            (r"(?:(?=[a-z])\w)+x", "abcx1", (0, 4)),
            (r"(?:(?![aeiou])[a-z])+", "rhythm and", (0, 6)),
            (r"^(?:(?!--).)*$", "a-b-c", (0, 5)),
            (r"(?:(?!q)x)*y", "xxxy", (0, 4)),
            (r"(?:(?!\n)[^\\])*\\", "ab\\c", (0, 3)),
            (r"(?:(?!b)[a-z])*", "", (0, 0)),
            (r"(?:(?!\u4e2d).)*", "caf\u00e9 \u4e2d", (0, 5)),
        ]
        for _ in range(HOT // 10):
            for pat, s, span in cases:
                m = re.match(pat, s)
                self.assertIsNotNone(m, pat)
                self.assertEqual(m.span(), span, pat)
        self.assertIsNone(re.match(r"^(?:(?!--).)*$", "a--b"))
        self.assertIsNone(re.match(r"a(?:(?!b)[a-z]){2,4}c", "abc"))
        self.assertEqual(re.findall(r"(?:(?!,)\S)+", "a,bb, c,,d"), ["a", "bb", "c", "d"])
        self.assertEqual(re.sub(r"(?:(?![aeiou])[a-z])+", "-", "strength"), "-e-")

    def test_backtracking_after_greedy(self):
        p = re.compile(r"(?:(?!z)\w)*(\w)(\w)!")
        for _ in range(HOT):
            m = p.match("abcd!")
            self.assertEqual(m.groups(), ("c", "d"))


if __name__ == "__main__":
    unittest.main()
