"""Set displays that unpack a sequence, and truth tests through `__bool__`.

`{*xs, x}` inserts a list's or tuple's items in compiled code when they
hash natively, and `any`, `all`, `filter(None, ...)` and `bool()` evaluate
a plain class's small `__bool__` in place. These tests pin the results for
every kind of source and item, the errors, and what a `__bool__` may do
that the shortcut must leave to the full protocol.
"""

import unittest

N = 3000


class Key:
    calls = []

    def __init__(self, v):
        self.v = v

    def __hash__(self):
        Key.calls.append(("hash", self.v))
        return hash(self.v)

    def __eq__(self, other):
        Key.calls.append(("eq", self.v))
        return isinstance(other, Key) and self.v == other.v


def members(s):
    return sorted(s, key=repr)


class SetDisplays(unittest.TestCase):
    def test_lists_and_tuples(self):
        xs = [1, 2, 3, 2, "a", (1, 2), None, 2.5, b"b"]
        t = (4, 5, 4)
        for i in range(N):
            a = {*xs, i}
            b = {i, *xs}
            c = {*xs, *t, i}
            d = {*xs}
            e = {*t, *xs, *t}
        want = set(xs)
        self.assertEqual(a, want | {N - 1})
        self.assertEqual(b, want | {N - 1})
        self.assertEqual(c, want | {4, 5, N - 1})
        self.assertEqual(d, want)
        self.assertEqual(e, want | {4, 5})
        self.assertEqual(len(d), 8)
        self.assertIs(type(a), set)

    def test_first_of_equal_keys_stays(self):
        for _ in range(200):
            s = {*[1, 1.0, True], *(0, 0.0, False)}
        self.assertEqual(members(s), [0, 1])
        self.assertEqual([type(x) for x in members(s)], [int, int])
        s = {*[True, 1], 1.0}
        self.assertEqual([type(x) for x in s], [bool])
        s = {*("ab", "ab"), "".join(["a", "b"])}
        self.assertEqual(s, {"ab"})

    def test_other_sources(self):
        def gen():
            yield 1
            yield 2

        d = {"k": 1, "j": 2}
        for i in range(300):
            s = {*{1, 2}, *frozenset((3,)), *gen(), *d, *"xy", *range(3), *d.values(), i}
        self.assertEqual(s, {1, 2, 3, "k", "j", "x", "y", 0, 299})
        self.assertEqual({*[], *()}, set())
        self.assertEqual({*[[]][:0]}, set())

    def test_items_that_run_code_or_fail(self):
        keys = [Key(1), Key(2), Key(1)]
        for _ in range(50):
            Key.calls.clear()
            s = {*keys, Key(2)}
            self.assertEqual(len(s), 2)
            self.assertEqual([c for c in Key.calls if c[0] == "hash"], [("hash", 1), ("hash", 2), ("hash", 1), ("hash", 2)])
        for bad in ([[1]], [1, {}], ([], 2), [(1, [2])]):
            with self.assertRaises(TypeError):
                {*bad, 0}
        with self.assertRaises(TypeError):
            {*5}
        nan = float("nan")
        s = {*[nan, nan], float("nan")}
        self.assertEqual(len(s), 2)

    def test_source_is_left_alone(self):
        xs = [3, 1, 2]
        for i in range(300):
            s = {*xs, i}
            s.add("extra")
        self.assertEqual(xs, [3, 1, 2])
        ys = [1]
        s = {*ys, *ys, *ys}
        ys.append(2)
        self.assertEqual(s, {1})


class Flag:
    def __init__(self, on):
        self.on = on

    def __bool__(self):
        return self.on


class Sized:
    def __init__(self, n):
        self.n = n

    def __len__(self):
        return self.n


class Counted:
    seen = 0

    def __init__(self, on):
        self.on = on

    def __bool__(self):
        Counted.seen += 1
        return self.on


class TruthTests(unittest.TestCase):
    def test_native_consumers(self):
        flags = [Flag(i % 3 == 0) for i in range(60)]
        for _ in range(200):
            self.assertTrue(any(flags))
            self.assertFalse(all(flags))
            self.assertEqual(len(list(filter(None, flags))), 20)
            self.assertEqual(sum(map(bool, flags)), 20)
            self.assertEqual([bool(f) for f in flags[:4]], [True, False, False, True])
            self.assertEqual(sum(1 for f in flags if f), 20)
            self.assertEqual(sum(1 for f in flags if not f), 40)
        self.assertFalse(any([Flag(False)] * 5))
        self.assertTrue(all([Flag(True)] * 5))

    def test_every_call_is_made_once(self):
        items = [Counted(False)] * 10 + [Counted(True)] + [Counted(False)] * 10
        for _ in range(300):
            Counted.seen = 0
            self.assertTrue(any(items))
            self.assertEqual(Counted.seen, 11)
            Counted.seen = 0
            self.assertEqual(len(list(filter(None, items))), 1)
            self.assertEqual(Counted.seen, 21)

    def test_answers_that_are_not_bools(self):
        class Wrong:
            def __init__(self, v):
                self.v = v

            def __bool__(self):
                return self.v

        for _ in range(100):
            self.assertTrue(any([Wrong(True)]))
            for bad in (1, 0, "x", None, 1.0):
                with self.assertRaises(TypeError):
                    bool(Wrong(bad))
                with self.assertRaises(TypeError):
                    any([Wrong(bad)])

    def test_protocol_cases(self):
        class Raises:
            def __bool__(self):
                raise KeyError("no")

        class Blocked:
            __bool__ = None

        class Both:
            def __bool__(self):
                return False

            def __len__(self):
                return 5

        class IntFlag(int):
            def __bool__(self):
                return False

        class Plain:
            pass

        shadowed = Flag(False)
        shadowed.__bool__ = lambda: True
        for _ in range(100):
            with self.assertRaises(KeyError):
                any([Raises()])
            with self.assertRaises(TypeError):
                bool(Blocked())
            self.assertFalse(any([Both(), Sized(0), IntFlag(7), shadowed, Flag(False)]))
            self.assertTrue(all([Sized(2), Plain(), Flag(True), object()]))
            self.assertEqual(list(filter(None, [Sized(0), Sized(1)]))[0].n, 1)

    def test_class_changes_between_tests(self):
        class Shifty:
            def __bool__(self):
                return True

        items = [Shifty() for _ in range(20)]
        for _ in range(100):
            self.assertTrue(all(items))
        Shifty.__bool__ = lambda self: False
        self.assertFalse(any(items))
        del Shifty.__bool__
        self.assertTrue(all(items))
        Shifty.__len__ = lambda self: 0
        self.assertFalse(any(items))


if __name__ == "__main__":
    unittest.main()
