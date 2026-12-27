"""Instances of subclasses of built-in types that keep the built-in's
constructor, and the release of long chains of objects."""

import gc
import threading
import unittest


class L(list):
    pass


class D(dict):
    pass


class S(set):
    pass


class F(frozenset):
    pass


class T(tuple):
    pass


class St(str):
    pass


class I(int):
    pass


class Fl(float):
    pass


class B(bytes):
    pass


class Ba(bytearray):
    pass


class E(Exception):
    pass


class Key:
    def __init__(self, k):
        self.k = k

    def __hash__(self):
        return hash(self.k)

    def __eq__(self, other):
        return isinstance(other, Key) and self.k == other.k


class Mapping:
    def keys(self):
        return ["x", "y"]

    def __getitem__(self, k):
        return k * 2


class Node:
    __slots__ = ("next",)


class Plain:
    pass


ROUNDS = 400


def star(cls, args, kwargs):
    return cls(*args, **kwargs)


class Construction(unittest.TestCase):
    def check(self, cls, base, args, value):
        for _ in range(ROUNDS):
            x = cls(*args)
            self.assertIs(type(x), cls)
            self.assertEqual(base(x), value)
            self.assertEqual(x.__dict__, {})
            x.tag = 1

    def test_plain_arguments(self):
        for cls, base, arg, value in [
            (L, list, (1, 2), [1, 2]),
            (L, list, [[1], 2], [[1], 2]),
            (L, list, "ab", ["a", "b"]),
            (L, list, range(3), [0, 1, 2]),
            (D, dict, {"a": 1}, {"a": 1}),
            (D, dict, [("a", 1), ["b", 2]], {"a": 1, "b": 2}),
            (D, dict, Mapping(), {"x": "xx", "y": "yy"}),
            (S, set, [1, 2, 1], {1, 2}),
            (S, set, {3}, {3}),
            (F, frozenset, (1, 1), frozenset([1])),
            (F, frozenset, frozenset([4]), frozenset([4])),
            (T, tuple, [1, 2], (1, 2)),
            (T, tuple, (1, 2), (1, 2)),
            (St, str, "abc", "abc"),
            (St, str, 12, "12"),
            (St, str, 1.5, "1.5"),
            (St, str, None, "None"),
            (I, int, 5, 5),
            (I, int, " 42 ", 42),
            (I, int, 2.75, 2),
            (I, int, True, 1),
            (I, int, 10**30, 10**30),
            (Fl, float, "2.5", 2.5),
            (Fl, float, 3, 3.0),
            (B, bytes, b"abc", b"abc"),
            (Ba, bytearray, b"abc", bytearray(b"abc")),
        ]:
            with self.subTest(cls=cls, arg=arg):
                self.check(cls, base, (arg,), value)
        for cls, base in [(L, list), (D, dict), (S, set), (F, frozenset),
                          (T, tuple), (St, str), (I, int), (Fl, float),
                          (B, bytes), (Ba, bytearray)]:
            with self.subTest(cls=cls):
                self.check(cls, base, (), base())

    def test_keywords(self):
        extra = {"b": 2, "a": 0}
        for _ in range(ROUNDS):
            self.assertEqual(D(a=1), {"a": 1})
            self.assertEqual(D({"a": 5, "c": 3}, a=1), {"a": 1, "c": 3})
            x = star(D, (), extra)
            x["z"] = 1
            self.assertEqual(extra, {"b": 2, "a": 0})
            self.assertEqual(x, {"b": 2, "a": 0, "z": 1})
            x = star(D, ([("a", 9), ("q", 1)],), extra)
            self.assertEqual(list(x.items()), [("a", 0), ("q", 1), ("b", 2)])
            with self.assertRaises(TypeError):
                star(D, (), {1: 2})
            with self.assertRaises(TypeError):
                L(a=1)
            with self.assertRaises(TypeError):
                S([1], a=1)

    def test_what_they_hold_is_their_own(self):
        for _ in range(ROUNDS):
            src = [1, 2]
            x = L(src)
            x.append(3)
            self.assertEqual(src, [1, 2])
            src = {1}
            x = S(src)
            x.add(2)
            self.assertEqual(src, {1})
            src = {"a": 1}
            x = D(src)
            x["b"] = 2
            self.assertEqual(src, {"a": 1})

    def test_errors(self):
        for _ in range(ROUNDS):
            for cls, args, error in [
                (I, ("zz",), ValueError),
                (I, (float("nan"),), ValueError),
                (I, (float("inf"),), OverflowError),
                (Fl, ("zz",), ValueError),
                (S, ([[1]],), TypeError),
                (F, ([bytearray(b"a")],), TypeError),
                (D, ([(1, 2, 3)],), ValueError),
                (D, ([([], 2)],), TypeError),
                (L, (5,), TypeError),
                (L, (1, 2), TypeError),
            ]:
                with self.assertRaises(error):
                    cls(*args)

    def test_keys_with_python_hashes(self):
        for _ in range(ROUNDS):
            self.assertEqual(len(S([Key(1), Key(1), Key(2)])), 2)
            self.assertEqual(D([(Key(1), 1), (Key(1), 2)])[Key(1)], 2)

    def test_attributes_do_not_pass_to_the_next(self):
        for i in range(3000):
            x = I(i)
            x.tag = i
            self.assertEqual((int(x), x.__dict__), (i, {"tag": i}))
            del x
            y = Plain()
            self.assertEqual(y.__dict__, {})
            self.assertNotIsInstance(y, int)
            y.other = 1
            del y
            z = I(i + 1)
            self.assertEqual(z, i + 1)
            self.assertFalse(hasattr(z, "tag"))

    def test_a_cycle_through_a_payload_type(self):
        for cls in (I, St):
            died = []

            class Watched(Plain):
                def __del__(self):
                    died.append(1)

            for _ in range(10):
                x = cls(7)
                x.me = x
                x.w = Watched()
            del x
            gc.collect()
            self.assertEqual(len(died), 10)

    def test_a_constructor_given_later(self):
        class Late(list):
            pass

        def make(arg):
            return Late(arg)

        for _ in range(ROUNDS):
            self.assertEqual(make([1]), [1])
        Late.__init__ = lambda self, arg: self.extend([9])
        for _ in range(ROUNDS):
            self.assertEqual(make([1]), [9])
        del Late.__init__
        Late.__new__ = lambda cls, arg: 5
        for _ in range(ROUNDS):
            self.assertEqual(make([1]), 5)

    def test_exceptions(self):
        for _ in range(ROUNDS):
            self.assertEqual(E().args, ())
            self.assertEqual(E(1).args, (1,))
            self.assertEqual(E(1, [2]).args, (1, [2]))

    def test_fromkeys(self):
        class Upper(dict):
            def __setitem__(self, k, v):
                dict.__setitem__(self, k.upper(), v)

        for _ in range(ROUNDS):
            x = D.fromkeys(("a", "b"), 1)
            self.assertIs(type(x), D)
            self.assertEqual(x, {"a": 1, "b": 1})
            self.assertEqual(Upper.fromkeys("ab"), {"A": None, "B": None})


class Chains(unittest.TestCase):
    """Releasing the head of a long chain must not nest one release in
    another for each link."""

    LINKS = 400_000

    def release_all(self):
        def slotted(head):
            n = Node()
            n.next = head
            return n

        def plain(head):
            p = Plain()
            p.next = head
            return p

        def error(head):
            return ValueError(head)

        def steps(head):
            yield head
            yield 1

        def suspended(head):
            g = steps(head)
            next(g)
            return g

        for link in (slotted, plain, error, suspended):
            died = []

            class Last:
                def __del__(self):
                    died.append(1)

            head = Last()
            for _ in range(self.LINKS):
                head = link(head)
            del head
            self.assertEqual(died, [1], link.__name__)

    def test_on_the_main_thread(self):
        self.release_all()

    def test_on_a_small_stack(self):
        failed = []

        def run():
            try:
                self.release_all()
            except BaseException as e:
                failed.append(e)

        old = threading.stack_size(1024 * 1024)
        try:
            t = threading.Thread(target=run)
            t.start()
            t.join()
        finally:
            threading.stack_size(old)
        self.assertEqual(failed, [])


if __name__ == "__main__":
    unittest.main()
