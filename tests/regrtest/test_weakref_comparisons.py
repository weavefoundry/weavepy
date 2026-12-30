"""Two weak references compare as the objects they refer to do: with the
objects' own answer, whatever it is, and its errors."""

import unittest
import weakref

N = 400


class Plain:
    pass


class Named:
    def __init__(self, name):
        self.name = name

    def __eq__(self, other):
        return isinstance(other, Named) and other.name == self.name

    def __hash__(self):
        return hash(self.name)


class Answers:
    """Its comparisons give what it holds, or raise it."""

    def __init__(self, answer):
        self.answer = answer

    def __eq__(self, other):
        if isinstance(self.answer, Exception):
            raise self.answer
        return self.answer

    def __ne__(self, other):
        return ("ne", self.answer)

    __hash__ = object.__hash__


def callback(ref):
    pass


def pair(x, y):
    return weakref.ref(x), weakref.ref(y, callback)


class Comparisons(unittest.TestCase):
    def test_identity(self):
        p, q = Plain(), Plain()
        a, b = pair(p, p)
        c = weakref.ref(q)
        self.assertIsNot(a, b)
        for _ in range(N):
            r = (a == b, a != b, a == c, a != c, a == a, a != a)
            if r != (True, False, False, True, True, False):
                self.fail(r)

    def test_python_method(self):
        p, q, o = Named("a"), Named("a"), Named("b")
        a, b = pair(p, q)
        c = weakref.ref(o)
        for _ in range(N):
            r = (a == b, a != b, a == c, a != c)
            if r != (True, False, False, True):
                self.fail(r)

    def test_other_answers(self):
        for answer in ((), ("x",), 0, 1, None):
            x, y = Answers(answer), Answers(answer)
            a, b = pair(x, y)
            for _ in range(N):
                eq, ne = a == b, a != b
                if eq is not answer or ne != ("ne", answer):
                    self.fail((eq, ne))
            # Even against itself.
            self.assertIs(a == a, answer)
            self.assertIs(a.__eq__(b), answer)
            self.assertEqual(a.__ne__(b), ("ne", answer))

    def test_error(self):
        x, y = Answers(ValueError("no")), Answers(0)
        a, b = pair(x, y)
        caught = 0
        for _ in range(N):
            try:
                a == b
            except ValueError:
                caught += 1
        self.assertEqual(caught, N)
        y.answer = x.answer
        with self.assertRaises(ValueError):
            [b].index(a)
        with self.assertRaises(ValueError):
            a in [b]

    def test_dead(self):
        p, q = Plain(), Plain()
        a, b = pair(p, p)
        c = weakref.ref(q)
        del p
        for _ in range(N):
            r = (a == b, a != b, a == c, c != a, a == a, a != a)
            if r != (False, True, False, True, True, False):
                self.fail(r)

    def test_other_kinds(self):
        p = Plain()
        a = weakref.ref(p)
        self.assertFalse(a == 1)
        self.assertTrue(a != 1)
        self.assertFalse(a == p)
        self.assertIs(a.__eq__(1), NotImplemented)
        self.assertIs(a.__ne__(1), NotImplemented)
        with self.assertRaises(TypeError):
            a < a

    def test_subclass(self):
        class Ref(weakref.ref):
            pass

        x = Named("a")
        y = Named("a")
        a, b = Ref(x), weakref.ref(y)
        for _ in range(N):
            r = (a == b, b == a, a != b)
            if r != (True, True, False):
                self.fail(r)


class Dictionaries(unittest.TestCase):
    def test_key_with_python_methods(self):
        keys = [Named(str(i)) for i in range(20)]
        d = weakref.WeakKeyDictionary((k, i) for i, k in enumerate(keys))
        for _ in range(N):
            for i in (0, 7, 19):
                if d[Named(str(i))] != i or d.get(keys[i]) != i:
                    self.fail(i)
                if Named("x") in d:
                    self.fail("x")
        del keys[7]
        k = None
        self.assertNotIn(Named("7"), d)
        self.assertEqual(len(d), 19)

    def test_answers_as_truth(self):
        # (The key's own reference has no callback: another object.)
        x = Answers(("yes",))
        d = weakref.WeakKeyDictionary({x: 1})
        z = Answers(())
        e = weakref.WeakKeyDictionary({z: 1})
        for _ in range(N):
            if d[x] != 1 or z in e:
                self.fail()

    def test_error_in_a_lookup(self):
        x = Answers(True)
        d = weakref.WeakKeyDictionary({x: 1})
        for _ in range(N):
            if d[x] != 1:
                self.fail()
        x.answer = ZeroDivisionError("x")
        for _ in range(N):
            try:
                d[x]
            except ZeroDivisionError:
                pass
            else:
                self.fail()


if __name__ == "__main__":
    unittest.main()
