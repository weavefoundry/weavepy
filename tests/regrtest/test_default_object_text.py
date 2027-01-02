"""str(), repr(), format() and f-strings of instances whose class keeps
object's own text, and list() or tuple() of instances whose __iter__ is
a generator: compiled code answers these in place."""

import unittest


class Plain:
    pass


class Slotted:
    __slots__ = ("a",)


class WithRepr:
    def __repr__(self):
        return "WithRepr!"


class InheritsRepr(WithRepr):
    pass


class WithStr:
    def __str__(self):
        return "WithStr!"


class WithFormat:
    def __format__(self, spec):
        return "fmt:" + spec


class IntSub(int):
    pass


class Err(Exception):
    pass


def default_text(o):
    return "<%s.%s object at %#x>" % (
        type(o).__module__, type(o).__qualname__, id(o))


def loop(f, n=300):
    out = None
    for _ in range(n):
        out = f()
    return out


class DefaultTextTest(unittest.TestCase):
    def test_plain(self):
        p = Plain()
        want = default_text(p)
        self.assertEqual(loop(lambda: str(p)), want)
        self.assertEqual(loop(lambda: repr(p)), want)
        self.assertEqual(loop(lambda: format(p)), want)
        self.assertEqual(loop(lambda: f"{p}"), want)
        self.assertEqual(loop(lambda: f"{p!r}"), want)
        self.assertEqual(loop(lambda: f"{p!s}"), want)
        self.assertEqual(loop(lambda: "%s" % (p,)), want)
        self.assertEqual(loop(lambda: "%r" % (p,)), want)

    def test_slotted_and_fresh(self):
        s = Slotted()
        self.assertEqual(loop(lambda: str(s)), default_text(s))
        out = loop(lambda: (lambda o: (str(o), default_text(o)))(Plain()))
        self.assertEqual(out[0], out[1])

    def test_nested_class_qualname(self):
        class Inner:
            pass
        i = Inner()
        self.assertIn("test_nested_class_qualname.<locals>.Inner",
                      loop(lambda: str(i)))
        self.assertEqual(loop(lambda: repr(i)), default_text(i))

    def test_own_methods_win(self):
        w, h, s, f = WithRepr(), InheritsRepr(), WithStr(), WithFormat()
        self.assertEqual(loop(lambda: str(w)), "WithRepr!")
        self.assertEqual(loop(lambda: f"{h}"), "WithRepr!")
        self.assertEqual(loop(lambda: repr(h)), "WithRepr!")
        self.assertEqual(loop(lambda: str(s)), "WithStr!")
        self.assertEqual(loop(lambda: f"{s}"), "WithStr!")
        self.assertEqual(loop(lambda: repr(s)), default_text(s))
        self.assertEqual(loop(lambda: f"{s!r}"), default_text(s))
        self.assertEqual(loop(lambda: format(f)), "fmt:")
        self.assertEqual(loop(lambda: f"{f}"), "fmt:")
        self.assertEqual(loop(lambda: str(f)), default_text(f))

    def test_builtin_singletons(self):
        for _ in range(300):
            self.assertEqual(repr(...), "Ellipsis")
            self.assertEqual(str(...), "Ellipsis")
            self.assertEqual(f"{...}", "Ellipsis")
            self.assertEqual(repr(NotImplemented), "NotImplemented")
            self.assertEqual("%s" % (NotImplemented,), "NotImplemented")
            self.assertEqual(format(None), "None")

    def test_builtin_payloads(self):
        n = IntSub(7)
        self.assertEqual(loop(lambda: str(n)), "7")
        self.assertEqual(loop(lambda: repr(n)), "7")
        self.assertEqual(loop(lambda: f"{n}"), "7")
        e = Err("boom")
        self.assertEqual(loop(lambda: str(e)), "boom")
        self.assertEqual(loop(lambda: repr(e)), "Err('boom')")

    def test_methods_added_later(self):
        class Late:
            pass
        o = Late()
        f = lambda: (str(o), repr(o), f"{o}", format(o))
        first = loop(f)
        self.assertEqual(first, (default_text(o),) * 4)
        Late.__repr__ = lambda self: "late repr"
        self.assertEqual(loop(f), ("late repr",) * 4)
        Late.__str__ = lambda self: "late str"
        self.assertEqual(loop(f), ("late str", "late repr",
                                  "late str", "late str"))
        del Late.__repr__, Late.__str__
        self.assertEqual(loop(f), first)

    def test_base_gains_method(self):
        class Base:
            pass
        class Kid(Base):
            pass
        k = Kid()
        f = lambda: (str(k), repr(k))
        self.assertEqual(loop(f), (default_text(k),) * 2)
        Base.__str__ = lambda self: "base str"
        self.assertEqual(loop(f), ("base str", default_text(k)))
        del Base.__str__

    def test_class_reassigned(self):
        o = Plain()
        f = lambda: str(o)
        self.assertEqual(loop(f), default_text(o))
        o.__class__ = WithStr
        self.assertEqual(loop(f), "WithStr!")
        o.__class__ = Plain
        self.assertEqual(loop(f), default_text(o))


class Vec:
    def __init__(self, x, y):
        self.x = x
        self.y = y

    def __iter__(self):
        yield self.x
        yield self.y


class Countdown:
    def __init__(self, n):
        self.n = n

    def __iter__(self):
        n = self.n
        while n:
            yield n
            n -= 1


class Breaks:
    def __iter__(self):
        yield 1
        raise KeyError("stop")


class Marks:
    def __init__(self, log):
        self.log = log

    def __iter__(self):
        try:
            yield 1
            yield 2
        finally:
            self.log.append("closed")


class Sized:
    calls = []

    def __init__(self, *xs):
        self.xs = xs

    def __len__(self):
        Sized.calls.append("len")
        return len(self.xs)

    def __iter__(self):
        Sized.calls.append("iter")
        yield from self.xs


class Hinted:
    def __init__(self, *xs):
        self.xs = xs

    def __iter__(self):
        Sized.calls.append("iter")
        yield from self.xs

    def __length_hint__(self):
        Sized.calls.append("hint")
        return 2


class GeneratorIterTest(unittest.TestCase):
    def test_size_asked_first(self):
        for _ in range(300):
            Sized.calls.clear()
            self.assertEqual(list(Sized(1, 2)), [1, 2])
            self.assertEqual(Sized.calls, ["len", "iter"])
            self.assertEqual(tuple(Sized(3)), (3,))
        for _ in range(300):
            Sized.calls.clear()
            self.assertEqual(list(Hinted(1, 2)), [1, 2])
            self.assertEqual(Sized.calls, ["hint", "iter"])

    def test_list_and_tuple(self):
        v = Vec(1, [2])
        self.assertEqual(loop(lambda: list(v)), [1, [2]])
        self.assertEqual(loop(lambda: tuple(v)), (1, [2]))
        self.assertEqual(loop(lambda: list(Vec("a", "b"))), ["a", "b"])
        self.assertEqual(loop(lambda: list(Countdown(4))), [4, 3, 2, 1])
        self.assertEqual(loop(lambda: tuple(Countdown(0))), ())

    def test_unpack(self):
        def f():
            a, b = Vec(3, "z")
            return a, b
        self.assertEqual(loop(f), (3, "z"))
        def g():
            a, b = Countdown(3)
        for _ in range(300):
            with self.assertRaises(ValueError):
                g()

    def test_raises_through(self):
        b = Breaks()
        for _ in range(300):
            with self.assertRaises(KeyError):
                list(b)

    def test_finally_runs(self):
        log = []
        m = Marks(log)
        self.assertEqual(loop(lambda: list(m), 50), [1, 2])
        self.assertEqual(log, ["closed"] * 50)

    def test_receiver_kept_alive(self):
        def f():
            return list(Vec(*[i for i in (5, 6)]))
        self.assertEqual(loop(f), [5, 6])


if __name__ == "__main__":
    unittest.main()
