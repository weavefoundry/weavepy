"""`object.__setattr__(self, name, value)` from a class's own `__setattr__`.

A class that filters or records attribute stores ends its `__setattr__`
with `object.__setattr__(self, name, value)` (or `super().__setattr__`),
which stores into the instance's attributes, a real `__dict__` among them
once `self.__dict__` has been taken, or runs a property's setter or a
descriptor's `__set__`. Each case runs hot and must agree with CPython.
"""

import unittest

N = 400

log = []


class Base:
    def __setattr__(self, name, value):
        if name == "forbidden":
            raise AttributeError(name)
        return object.__setattr__(self, name, value)


class Plain(Base):
    def __init__(self):
        self.a = 0


class Real(Base):
    def __init__(self):
        d = self.__dict__
        d["a"] = 0
        d["hidden"] = "h"


class Super:
    def __setattr__(self, name, value):
        if name == "forbidden":
            raise AttributeError(name)
        super().__setattr__(name, value)


class WithProps(Base):
    def __init__(self):
        self.__dict__["_x"] = 0
        self.__dict__["_log"] = []

    @property
    def x(self):
        return self._x

    @x.setter
    def x(self, value):
        self.__dict__["_x"] = value * 2

    @property
    def readonly(self):
        return "ro"

    @property
    def picky(self):
        return None

    @picky.setter
    def picky(self, value):
        if value % 7 == 0:
            raise ValueError(value)
        self._log.append(value)

    @property
    def chatty(self):
        return None

    @chatty.setter
    def chatty(self, value):
        return "ignored result"


class Descr:
    def __get__(self, obj, owner=None):
        return obj.__dict__.get("_d", "unset")

    def __set__(self, obj, value):
        obj.__dict__["_d"] = ("descr", value)


class WithDescr(Base):
    d = Descr()


class Slotted:
    __slots__ = ("s", "__dict__")

    def __setattr__(self, name, value):
        return object.__setattr__(self, name, value)


class Dying:
    def __init__(self, tag):
        self.tag = tag

    def __del__(self):
        log.append(self.tag)


class ObjectSetattrCallTests(unittest.TestCase):
    def test_plain_and_real_dictionary(self):
        def run(cls):
            o = cls()
            total = 0
            for i in range(N):
                o.a = i
                o.b = i + 1
                total += o.a + o.b
            return total, sorted(vars(o))

        want = N * N
        self.assertEqual(run(Plain), (want, ["a", "b"]))
        self.assertEqual(run(Real), (want, ["a", "b", "hidden"]))

    def test_refused_name(self):
        def run(cls):
            o = cls()
            seen = set()
            for i in range(N):
                try:
                    o.forbidden = i
                except AttributeError as e:
                    seen.add(str(e))
                o.fine = i
            return seen, o.fine, hasattr(o, "forbidden")

        self.assertEqual(run(Plain), ({"forbidden"}, N - 1, False))
        self.assertEqual(run(Real), ({"forbidden"}, N - 1, False))

    def test_super_spelling(self):
        def run():
            o = Super()
            o.__dict__["seed"] = 1
            for i in range(N):
                o.a = i
                o.seed += 1
            return o.a, o.seed

        self.assertEqual(run(), (N - 1, N + 1))

    def test_property_setter(self):
        def run():
            o = WithProps()
            out = set()
            for i in range(N):
                o.x = i
                out.add(o.x == 2 * i)
                r = object.__setattr__(o, "chatty", i)
                out.add(r)
            return out

        self.assertEqual(run(), {True, None})

    def test_setter_that_raises(self):
        def run():
            o = WithProps()
            errors = 0
            for i in range(N):
                try:
                    o.picky = i
                except ValueError:
                    errors += 1
            return errors, len(o._log)

        self.assertEqual(run(), ((N + 6) // 7, N - (N + 6) // 7))

    def test_read_only_property(self):
        def run():
            o = WithProps()
            seen = set()
            for i in range(N):
                try:
                    o.readonly = i
                except AttributeError as e:
                    seen.add("readonly" in str(e) and "setter" in str(e))
            return seen, o.readonly

        self.assertEqual(run(), ({True}, "ro"))

    def test_descriptor_and_slots(self):
        def run():
            o = WithDescr()
            s = Slotted()
            out = set()
            for i in range(N):
                o.d = i
                s.s = i
                s.t = -i
                out.add((o.d == ("descr", i), s.s == i, s.t == -i))
            return out, sorted(vars(s))

        self.assertEqual(run(), ({(True, True, True)}, ["t"]))

    def test_displaced_values_die_in_order(self):
        def run(cls):
            del log[:]
            o = cls()
            for i in range(6):
                o.a = Dying(i)
                log.append("stored %d" % i)
            return list(log)

        want = ["stored 0"]
        for i in range(1, 6):
            want += [i - 1, "stored %d" % i]
        self.assertEqual(run(Plain), want)
        self.assertEqual(run(Real), want)

    def test_class_gains_a_property(self):
        class Local(Base):
            def __init__(self):
                self.__dict__["seen"] = []

        def run():
            o = Local()
            for i in range(N):
                if i == N // 2:
                    Local.a = property(
                        lambda self: "prop",
                        lambda self, v: self.seen.append(v),
                    )
                o.a = i
            return o.a, len(o.seen), o.__dict__["a"]

        self.assertEqual(run(), ("prop", N - N // 2, N // 2 - 1))

    def test_dunder_and_odd_names(self):
        def run():
            o = Real()
            seen = set()
            for i in range(N // 4):
                o.__doc__ = "d%d" % (i % 2)
                seen.add(o.__doc__)
                object.__setattr__(o, "x" * (i % 3 + 1), i)
                try:
                    object.__setattr__(o, 5, i)
                except TypeError:
                    seen.add("type error")
            return seen, sorted(k for k in vars(o) if k.startswith("x"))

        self.assertEqual(run(), ({"d0", "d1", "type error"}, ["x", "xx", "xxx"]))

    def test_dict_replaced_while_warm(self):
        def run():
            o = Plain()
            other = {"a": "other"}
            for i in range(N):
                if i == N // 2:
                    o.__dict__ = other
                o.a = i
                o.b = i
            return other["a"], other["b"], o.a

        self.assertEqual(run(), (N - 1, N - 1, N - 1))


def delegating(name):
    attr = "_d_" + name

    def _get(self, name=name, attr=attr):
        return self.__dict__.get(attr, "unset")

    def _set(self, value, name=name, attr=attr):
        self.__dict__[attr] = (name, value)

    return property(_get, _set)


class SetterShapeTests(unittest.TestCase):
    def test_setter_with_defaults(self):
        class Local(Base):
            count = delegating("count")
            called = delegating("called")

        class LocalSuper(Super):
            count = delegating("count")
            called = delegating("called")

        def run(cls):
            o = cls()
            out = set()
            for i in range(N):
                o.count = i
                o.called = True
                out.add((o.count == ("count", i), o.called))
            return out, sorted(vars(o))

        want = ({(True, ("called", True))}, ["_d_called", "_d_count"])
        self.assertEqual(run(Local), want)
        self.assertEqual(run(LocalSuper), want)

    def test_setter_through_the_hook_again(self):
        # The setter's own store goes through the class's `__setattr__`.
        class Local(Base):
            @property
            def x(self):
                return self._x

            @x.setter
            def x(self, value):
                self._x = value + 1
                self.count = getattr(self, "count", 0) + 1

        def run():
            o = Local()
            total = 0
            for i in range(N):
                o.x = i
                total += o.x
            return total, o.count

        self.assertEqual(run(), (N * (N + 1) // 2, N))

    def test_setter_replaced_while_warm(self):
        class Local(Base):
            def __init__(self):
                self.__dict__["log"] = []

            @property
            def x(self):
                return None

            @x.setter
            def x(self, value):
                self.log.append(("first", value))

        def second(self, value):
            self.log.append(("second", value))

        def run():
            o = Local()
            for i in range(N):
                if i == N // 3:
                    Local.x = Local.x.setter(second)
                if i == 2 * N // 3:
                    del Local.x
                o.x = i
            kinds = [k for k, _ in o.log]
            return kinds.count("first"), kinds.count("second"), o.x

        self.assertEqual(run(), (N // 3, 2 * N // 3 - N // 3, N - 1))

    def test_error_frames(self):
        class Local(Base):
            @property
            def x(self):
                return None

            @x.setter
            def x(self, value):
                if value == N - 1:
                    raise ValueError("last")

        def run():
            o = Local()
            try:
                for i in range(N):
                    o.x = i
            except ValueError as e:
                names = []
                tb = e.__traceback__
                while tb is not None:
                    names.append(tb.tb_frame.f_code.co_name)
                    tb = tb.tb_next
                return names
            return None

        self.assertEqual(run(), ["run", "__setattr__", "x"])

    def test_setter_that_is_not_a_plain_function(self):
        calls = []

        class Callable:
            def __call__(self, obj, value):
                calls.append(value)

        class Local(Base):
            x = property(lambda self: None, Callable())
            y = property(lambda self: None, calls.append)

        def run():
            o = Local()
            for i in range(N // 4):
                o.x = i
            try:
                o.y = 1
            except TypeError:
                return len(calls)
            return "no error"

        self.assertEqual(run(), N // 4)

    def test_direct_calls_outside_a_hook(self):
        class Local:
            def __init__(self):
                self.seen = []

            @property
            def x(self):
                return len(self.seen)

            @x.setter
            def x(self, value):
                self.seen.append(value)

        def run():
            o = Local()
            out = set()
            for i in range(N):
                out.add(object.__setattr__(o, "x", i))
                out.add(o.x == i + 1)
            return out, len(o.seen)

        self.assertEqual(run(), ({None, True}, N))


class GetattributeClassStoreTests(unittest.TestCase):
    # A class's own `__getattribute__` has no part in a store.
    def test_stores_in_init(self):
        reads = []

        class Guarded(tuple):
            def __new__(cls, value=(), name=None):
                return tuple.__new__(cls, value)

            def __init__(self, value=(), name=None):
                self._name = name
                self._parent = None
                self._flag = True

            def __getattribute__(self, attr):
                if attr == "count":
                    raise AttributeError(attr)
                reads.append(attr)
                return tuple.__getattribute__(self, attr)

        def run():
            out = set()
            for i in range(N):
                g = Guarded((1, 2), name="n%d" % (i % 3))
                d = object.__getattribute__(g, "__dict__")
                out.add((tuple(g), tuple(sorted(d.items(), key=repr))))
            g = Guarded((3,), name="x")
            return len(out), g._name, hasattr(g, "count"), reads[-1]

        self.assertEqual(run(), (3, "x", False, "_name"))

    def test_class_gains_a_setattr(self):
        class Local:
            def __getattribute__(self, attr):
                return object.__getattribute__(self, attr)

        seen = []

        def hook(self, name, value):
            seen.append(name)
            object.__setattr__(self, name, value)

        def run():
            o = Local()
            for i in range(N):
                if i == N // 2:
                    Local.__setattr__ = hook
                if i == N - 10:
                    del Local.__setattr__
                o.a = i
            return o.a, len(seen)

        self.assertEqual(run(), (N - 1, N - 10 - N // 2))

    def test_class_gains_a_descriptor(self):
        class Local:
            def __getattribute__(self, attr):
                return object.__getattribute__(self, attr)

        class Descr:
            def __get__(self, obj, owner=None):
                return "descr"

            def __set__(self, obj, value):
                obj.__dict__["shadow"] = value

        def run():
            o = Local()
            for i in range(N):
                if i == N // 2:
                    Local.a = Descr()
                o.a = i
            return o.a, o.__dict__["a"], o.__dict__["shadow"]

        self.assertEqual(run(), ("descr", N // 2 - 1, N - 1))


class DeclinedStoresOnGetattrClasses(unittest.TestCase):
    """A store the builtin's quick half leaves (a dunder name, a bound
    method value) is still a store, on a class with a ``__getattr__``
    too: every pass checks the instance holds the value and the call
    gave ``None``."""

    NAMES = ("__name__", "__zz__", "__wrapped__", "plain", "args")

    def check(self, cls, store):
        def meth(self):
            return 1

        for name in self.NAMES:
            for i in range(N):
                o = cls()
                r = store(o, name, i)
                self.assertIsNone(r)
                self.assertEqual(o.__dict__[name], i)
                self.assertEqual(getattr(o, name), i)
            o = cls()
            for i in range(N):
                r = store(o, name, o.__init__ if i % 2 else i)
                self.assertIsNone(r)
                self.assertIn(name, o.__dict__)

    def test_direct_call(self):
        class Hooked:
            def __getattr__(self, name):
                raise AttributeError(name)

        self.check(Hooked, lambda o, n, v: object.__setattr__(o, n, v))

    def test_direct_call_hook_answers(self):
        class Answers:
            def __getattr__(self, name):
                return ("hook", name)

        self.check(Answers, lambda o, n, v: object.__setattr__(o, n, v))

    def test_forwarding_setattr(self):
        class Forwards:
            def __setattr__(self, name, value):
                return object.__setattr__(self, name, value)

            def __getattr__(self, name):
                raise AttributeError(name)

        self.check(Forwards, lambda o, n, v: setattr(o, n, v))
        self.check(Forwards, lambda o, n, v: o.__setattr__(n, v))

    def test_super_setattr(self):
        class Supers:
            def __setattr__(self, name, value):
                return super().__setattr__(name, value)

            def __getattr__(self, name):
                raise AttributeError(name)

        self.check(Supers, lambda o, n, v: setattr(o, n, v))

    def test_real_dict_instances(self):
        class Real:
            def __init__(self):
                self.__dict__["seed"] = 1

            def __setattr__(self, name, value):
                return object.__setattr__(self, name, value)

            def __getattr__(self, name):
                raise AttributeError(name)

        self.check(Real, lambda o, n, v: setattr(o, n, v))

    def test_dunder_store_statement(self):
        class Forwards:
            def __setattr__(self, name, value):
                return object.__setattr__(self, name, value)

            def __getattr__(self, name):
                raise AttributeError(name)

        def run():
            bad = 0
            for i in range(N):
                o = Forwards()
                try:
                    o.__name__
                    bad += 1
                except AttributeError:
                    pass
                o.__name__ = i
                if o.__name__ != i or o.__dict__["__name__"] != i:
                    bad += 1
            return bad

        self.assertEqual(run(), 0)

    def test_mock_name(self):
        from unittest.mock import Mock

        for i in range(300):
            mock = Mock()
            self.assertRaises(AttributeError, lambda: mock.__name__)
            mock.__name__ = "foo"
            self.assertEqual(mock.__name__, "foo")


if __name__ == "__main__":
    unittest.main()
