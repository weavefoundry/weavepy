"""Keyword calls of classes whose `__new__` is written in Python.

`cls(a, key=v)` calls `cls.__new__(cls, a, key=v)` and then, for an
instance of the class, `__init__(self, a, key=v)`, each bound as any
keyword call binds its function. Each case runs hot and must agree with
CPython: defaults, keyword-only parameters and `**extra`, a `__new__`
that returns something else, subclasses, errors raised by either binding,
and the order in which arguments die.
"""

import functools
import unittest

N = 400

log = []


class Pair:
    def __new__(cls, value=(), two=False, **extra):
        self = object.__new__(cls)
        self.value = value
        self.extra = extra
        return self

    def __init__(self, value=(), two=False, **extra):
        self.two = two


class Call(tuple):
    def __new__(cls, value=(), name="", two=False):
        if two:
            return tuple.__new__(cls, value)
        return tuple.__new__(cls, (name,) + tuple(value))

    def __init__(self, value=(), name=None, two=False):
        self._name = name


class Maybe:
    def __new__(cls, kind=0):
        if kind == 1:
            return 5
        if kind == 2:
            return object.__new__(Unrelated)
        if kind == 3:
            return object.__new__(MaybeSub)
        return object.__new__(cls)

    def __init__(self, kind=0):
        log.append((type(self).__name__, kind))


class MaybeSub(Maybe):
    def __init__(self, kind=0):
        log.append(("sub init", kind))


class Unrelated:
    def __init__(self, *args, **kw):
        log.append("never")


class Strict:
    def __new__(cls, a, *, b):
        return object.__new__(cls)

    def __init__(self, a, *, b):
        self.ab = (a, b)


class NewOnly:
    def __new__(cls, a, scale=1):
        self = object.__new__(cls)
        self.v = a * scale
        return self


class InitDiffers:
    def __new__(cls, *args, **kw):
        return object.__new__(cls)

    def __init__(self, a, b=2):
        self.ab = (a, b)


class Dying:
    def __init__(self, tag):
        self.tag = tag

    def __del__(self):
        log.append("died %s" % self.tag)


class Keeps:
    def __new__(cls, a, b=None):
        log.append("new")
        return object.__new__(cls)

    def __init__(self, a, b=None):
        log.append("init")


class KeywordNewTests(unittest.TestCase):
    def test_both_functions_take_the_arguments(self):
        def run():
            out = set()
            for i in range(N):
                o = Pair((1, 2), two=True, z=i % 2)
                out.add((o.value, o.two, tuple(o.extra.items())))
                o = Pair(value="v")
                out.add((o.value, o.two, tuple(o.extra.items())))
            return out

        self.assertEqual(
            run(),
            {((1, 2), True, (("z", 0),)), ((1, 2), True, (("z", 1),)), ("v", False, ())},
        )

    def test_tuple_subclass(self):
        def run():
            out = set()
            for i in range(N):
                t = Call((1, 2), two=True)
                out.add((tuple(t), t._name))
                t = Call((1, 2), name="n")
                out.add((tuple(t), t._name))
                t = Call(value=(3,), name="m", two=False)
                out.add((tuple(t), t._name))
            return out

        self.assertEqual(
            run(), {(("m", 3), "m"), (("n", 1, 2), "n"), ((1, 2), None)}
        )

    def test_new_returns_something_else(self):
        def run():
            del log[:]
            out = []
            for i in range(N // 4):
                out.append(Maybe(kind=1))
                out.append(type(Maybe(kind=2)).__name__)
                out.append(type(Maybe(kind=3)).__name__)
                out.append(type(Maybe(kind=0)).__name__)
                out.append(type(MaybeSub(kind=0)).__name__)
            return set(out), sorted(set(log), key=repr)

        self.assertEqual(
            run(),
            (
                {5, "Unrelated", "MaybeSub", "Maybe"},
                [("Maybe", 0), ("sub init", 0), ("sub init", 3)],
            ),
        )

    def test_binding_errors(self):
        def run():
            seen = set()
            for i in range(N // 2):
                seen.add(Strict(1, b=i % 2).ab)
                for bad in (
                    lambda: Strict(1, c=2),
                    lambda: Strict(b=2),
                    lambda: Strict(1, 2, b=3),
                    lambda: Pair(1, 2, 3),
                    lambda: Pair(1, value=2),
                    lambda: InitDiffers(1, c=3),
                    lambda: InitDiffers(b=3),
                ):
                    try:
                        bad()
                    except TypeError as e:
                        seen.add(type(e).__name__)
                    else:
                        seen.add("no error")
            return seen

        self.assertEqual(run(), {(1, 0), (1, 1), "TypeError"})

    def test_init_binds_its_own_way(self):
        def run():
            return {InitDiffers(1, b=i % 3).ab for i in range(N)} | {
                InitDiffers(a=7).ab
            }

        self.assertEqual(run(), {(1, 0), (1, 1), (1, 2), (7, 2)})

    def test_no_init_of_its_own(self):
        def run():
            return {NewOnly(i % 2, scale=3).v for i in range(N)} | {
                NewOnly(a=4).v,
                NewOnly(a=4, scale=2).v,
            }

        self.assertEqual(run(), {0, 3, 4, 8})

    def test_partial_and_mapping_calls(self):
        def run():
            make = functools.partial(Pair, two=True)
            kw = {"two": False, "tag": "t"}
            out = set()
            for i in range(N):
                o = make((i % 2,), z=1)
                out.add((o.value, o.two, tuple(o.extra.items())))
                o = Pair((9,), **kw)
                out.add((o.value, o.two, tuple(o.extra.items())))
            return out

        self.assertEqual(
            run(),
            {
                ((0,), True, (("z", 1),)),
                ((1,), True, (("z", 1),)),
                ((9,), False, (("tag", "t"),)),
            },
        )

    def test_arguments_die_after_init(self):
        def run():
            del log[:]
            for i in range(3):
                Keeps(Dying(i), b=Dying("b%d" % i))
                log.append("after %d" % i)
            return list(log)

        want = []
        for i in range(3):
            want += ["new", "init"]
            got = ["died %d" % i, "died b%d" % i]
            want += got + ["after %d" % i]
        got = run()
        # (The two arguments die together, in either order.)
        self.assertEqual(len(got), len(want))
        for k in range(0, len(want), 5):
            self.assertEqual(got[k : k + 2], want[k : k + 2])
            self.assertEqual(sorted(got[k + 2 : k + 4]), sorted(want[k + 2 : k + 4]))
            self.assertEqual(got[k + 4], want[k + 4])

    def test_new_replaced_while_warm(self):
        class Local:
            def __new__(cls, a, b=0):
                self = object.__new__(cls)
                self.how = "first"
                return self

            def __init__(self, a, b=0):
                self.ab = (a, b)

        def second(cls, a, b=0):
            self = object.__new__(cls)
            self.how = "second"
            return self

        def run():
            out = []
            for i in range(N):
                if i == N // 2:
                    Local.__new__ = second
                if i == N - 10:
                    Local.__init__ = lambda self, a, b=0: setattr(
                        self, "ab", (b, a)
                    )
                o = Local(1, b=2)
                out.append((o.how, o.ab))
            return out[0], out[N // 2], out[-1], len(set(out))

        self.assertEqual(
            run(),
            (("first", (1, 2)), ("second", (1, 2)), ("second", (2, 1)), 3),
        )

    def test_error_inside_new_and_init(self):
        class Boom:
            def __new__(cls, a, fail=None):
                if fail == "new":
                    raise KeyError("new")
                return object.__new__(cls)

            def __init__(self, a, fail=None):
                if fail == "init":
                    raise IndexError("init")
                self.a = a

        def run():
            seen = set()
            for i in range(N):
                for fail in ("new", "init", None):
                    try:
                        seen.add(Boom(i % 2, fail=fail).a)
                    except (KeyError, IndexError) as e:
                        seen.add(e.args[0])
            return seen

        self.assertEqual(run(), {0, 1, "new", "init"})


if __name__ == "__main__":
    unittest.main()
