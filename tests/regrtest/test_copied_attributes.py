"""Copies made by handing over a dictionary, sets asked about the characters
of a text, and generators whose properties call functions."""

import functools
import gc
import sys
import unittest
import weakref

ROUNDS = 400


class Options:
    limit = 10

    def __init__(self, **values):
        self.__dict__.update(values)

    def copy(self):
        new = Options.__new__(Options)
        new.__dict__ = self.__dict__.copy()
        return new

    def share(self):
        new = Options.__new__(Options)
        new.__dict__ = self.__dict__
        return new


class DictAssignment(unittest.TestCase):
    def test_copy_is_separate(self):
        a = Options(width=1, height=[2])
        for i in range(ROUNDS):
            b = a.copy()
            b.width = i
            b.extra = i
            self.assertEqual((a.width, b.width, b.extra), (1, i, i))
            self.assertIs(b.height, a.height)
            self.assertEqual(b.limit, 10)
            self.assertFalse(hasattr(a, "extra"))
            self.assertEqual(vars(b), {"width": i, "height": [2], "extra": i})

    def test_shared_dictionary_is_the_same_object(self):
        a = Options(width=1)
        for i in range(ROUNDS):
            b = a.share()
            self.assertIs(b.__dict__, a.__dict__)
            b.width = i
            self.assertEqual(a.width, i)
        del b.width
        self.assertFalse(hasattr(a, "width"))

    def test_replaces_attributes(self):
        def fill(new, d):
            new.__dict__ = d

        for i in range(ROUNDS):
            o = Options()
            if i % 2:
                o.old = i
            d = {"x": i}
            fill(o, d)
            self.assertIs(o.__dict__, d)
            self.assertFalse(hasattr(o, "old"))
            d["y"] = 2
            self.assertEqual((o.x, o.y), (i, 2))

    def test_replaced_values_are_finalized(self):
        seen = []

        class Tell:
            def __del__(self):
                seen.append(1)

        def fill(new, d):
            new.__dict__ = d

        for i in range(ROUNDS):
            o = Options()
            o.tell = Tell()
            fill(o, {})
            self.assertEqual(len(seen), i + 1)

    def test_not_a_dictionary(self):
        def fill(new, d):
            new.__dict__ = d

        for i in range(ROUNDS):
            fill(Options(), {})
        for bad in (None, 3, [("a", 1)], "abc"):
            with self.assertRaises(TypeError):
                fill(Options(), bad)

    def test_dictionary_subclass(self):
        class D(dict):
            pass

        def fill(new, d):
            new.__dict__ = d
            return new

        for i in range(ROUNDS):
            o = fill(Options(), D(a=i))
            self.assertEqual(o.a, i)

    def test_classes_that_say_otherwise(self):
        def fill(new, d):
            new.__dict__ = d

        class Slotted:
            __slots__ = ("a",)

        class Hooked:
            def __setattr__(self, name, value):
                raise KeyError(name)

        class Own:
            stored = None

            @property
            def __dict__(self):
                return {"own": 1}

            @__dict__.setter
            def __dict__(self, value):
                type(self).stored = value

            @__dict__.deleter
            def __dict__(self):
                type(self).stored = "deleted"

        for i in range(ROUNDS):
            fill(Options(), {})
        with self.assertRaises(AttributeError):
            fill(Slotted(), {})
        with self.assertRaises(KeyError):
            fill(Hooked(), {})
        o = Own()
        d = {"z": 1}
        fill(o, d)
        self.assertIs(Own.stored, d)
        with self.assertRaises(AttributeError):
            o.z
        del o.__dict__
        self.assertEqual(Own.stored, "deleted")

    def test_module_subclass(self):
        class M(type(sys)):
            pass

        def fill(new, d):
            new.__dict__ = d

        for i in range(ROUNDS):
            fill(Options(), {})
        with self.assertRaises(AttributeError):
            fill(M("m"), {})

    def test_cycles_are_collected(self):
        refs = []
        for i in range(50):
            o = Options()
            d = {}
            o.__dict__ = d
            d["me"] = o
            refs.append(weakref.ref(o))
        del o, d
        gc.collect()
        self.assertEqual([r for r in refs if r() is not None], [])


class SupersetOfText(unittest.TestCase):
    def test_texts(self):
        chars = frozenset("abc def")
        for kind in (set, frozenset):
            s = kind(chars)
            for i in range(ROUNDS // 4):
                self.assertTrue(s.issuperset("abcabc fed"))
                self.assertTrue(s.issuperset(""))
                self.assertFalse(s.issuperset("abcx"))
                self.assertFalse(s.issuperset("x" * 1000))
                self.assertTrue(s.issuperset("a" * 1000))
                self.assertFalse(s.issuperset("abc\xe9"))
                self.assertFalse(s.issuperset("\u4e2d"))
        self.assertTrue(set("a\xe9\u4e2d").issuperset("\u4e2d\xe9a"))
        self.assertFalse(set().issuperset("a"))
        self.assertTrue(set().issuperset(""))
        self.assertTrue({"\0", "\x7f"}.issuperset("\x7f\0\x7f"))

    def test_keys_of_other_kinds(self):
        class Like:
            asked = 0

            def __hash__(self):
                return hash("q")

            def __eq__(self, other):
                Like.asked += 1
                return other == "q"

        s = {Like(), "a"}
        for i in range(20):
            self.assertTrue(s.issuperset("aq"))
        self.assertGreater(Like.asked, 0)

        class Fails(Like):
            __hash__ = Like.__hash__

            def __eq__(self, other):
                raise ZeroDivisionError

        with self.assertRaises(ZeroDivisionError):
            {Fails()}.issuperset("q")
        self.assertFalse({97, b"a"}.issuperset("a"))


@functools.lru_cache(maxsize=None)
def width(text):
    return len(text)


def measure(text):
    return width(text)


class Piece:
    def __init__(self, text):
        self.text = text

    @property
    def plain(self):
        return len(self.text)

    @property
    def size(self):
        return measure(self.text)

    @property
    def fails(self):
        return measure(self.text) // 0


class PropertiesInGenerators(unittest.TestCase):
    def test_totals(self):
        for count in (0, 1, 2, 9):
            pieces = [Piece("x" * i) for i in range(count)]
            want = sum(range(count))
            for i in range(ROUNDS):
                self.assertEqual(sum(p.size for p in pieces), want)
                self.assertEqual(sum(p.plain for p in pieces), want)
            self.assertEqual(max((p.size for p in pieces), default=0),
                             max(0, count - 1))
            self.assertEqual([*(p.size for p in pieces)], list(range(count)))
            self.assertEqual(any(p.size == 1 for p in pieces), count > 1)

    def test_a_getter_that_raises(self):
        pieces = [Piece("ab")]
        for i in range(ROUNDS):
            with self.assertRaises(ZeroDivisionError):
                sum(p.fails for p in pieces)

    def test_mixed_getters(self):
        pieces = [Piece("ab"), Piece("c")]
        for i in range(ROUNDS):
            gen = (p.size + p.plain for p in pieces)
            self.assertEqual(next(gen), 4)
            self.assertEqual(sum(gen), 2)
            with self.assertRaises(StopIteration):
                next(gen)


if __name__ == "__main__":
    unittest.main()
