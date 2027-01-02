"""`functools.update_wrapper` of wrappers that are objects: plain instances,
`lru_cache`'s, and ones whose classes have a say in their attributes.
"""

import functools
import unittest


def wrapped(a: int, b=1):
    "wrapped's doc"
    return a


wrapped.tag = ["tag"]


class Plain:
    "a class's doc"

    def __call__(self, a):
        return a


class UpdateWrapperOfObjects(unittest.TestCase):
    def check(self, w, f=wrapped):
        self.assertEqual(w.__module__, f.__module__)
        self.assertEqual(w.__name__, f.__name__)
        self.assertEqual(w.__qualname__, f.__qualname__)
        self.assertEqual(w.__doc__, f.__doc__)
        self.assertIs(w.__wrapped__, f)
        self.assertEqual(list(vars(w))[-1], "__wrapped__")

    def test_plain_instances(self):
        for _ in range(60):
            w = Plain()
            w.own = 1
            self.assertIs(functools.update_wrapper(w, wrapped), w)
            self.check(w)
            self.assertEqual(w.own, 1)
            self.assertIs(w.tag, wrapped.tag)
            self.assertEqual(w.__type_params__, ())
            self.assertEqual(list(vars(w)), [
                "own", "__module__", "__name__", "__qualname__", "__doc__",
                "__annotate__", "__type_params__", "tag", "__wrapped__"])
        self.assertEqual(Plain.__doc__, "a class's doc")
        self.assertEqual(Plain.__name__, "Plain")

    def test_lru_caches(self):
        for _ in range(60):
            for w in (functools.lru_cache(wrapped),
                      functools.lru_cache(maxsize=None)(wrapped),
                      functools.cache(wrapped)):
                self.check(w)
                self.assertEqual(w(3), 3)
                self.assertIs(w.tag, wrapped.tag)
                self.assertEqual(w.cache_info().misses, 1)
                self.assertIn("maxsize", w.cache_parameters())
            w = functools.lru_cache(len)
            self.assertEqual(w.__name__, "len")
            self.assertEqual(w.__module__, "builtins")
            self.assertIs(w.__wrapped__, len)
            self.assertNotIn("__annotate__", vars(w))

    def test_partials(self):
        f = functools.partial(wrapped, 1)
        f.extra = 2
        w = functools.update_wrapper(Plain(), f)
        self.assertEqual(w.extra, 2)
        self.assertIs(w.__wrapped__, f)
        self.assertNotIn("__name__", vars(w))
        w = functools.update_wrapper(functools.partial(wrapped), wrapped)
        self.check(w)

    def test_classes_with_a_say(self):
        log = []

        class Hooked(Plain):
            def __setattr__(self, name, value):
                log.append(name)
                super().__setattr__(name, value)

        class Named(Plain):
            @property
            def __name__(self):
                return "its own"

            @__name__.setter
            def __name__(self, value):
                log.append(("name", value))

        class Fixed(Plain):
            @property
            def __name__(self):
                return "fixed"

        class Reads(Plain):
            def __getattribute__(self, name):
                log.append(name)
                return super().__getattribute__(name)

        class Slotted:
            __slots__ = ("__name__", "__dict__")

        class Bare:
            __slots__ = ("x",)

        for _ in range(30):
            del log[:]
            self.check(functools.update_wrapper(Hooked(), wrapped))
            self.assertEqual(log, list(functools.WRAPPER_ASSIGNMENTS)
                             + ["__wrapped__"])
            del log[:]
            w = functools.update_wrapper(Named(), wrapped)
            self.assertEqual(log, [("name", "wrapped")])
            self.assertEqual(w.__name__, "its own")
            self.assertEqual(w.__qualname__, "wrapped")
            w = Fixed()
            with self.assertRaises(AttributeError):
                functools.update_wrapper(w, wrapped)
            self.assertEqual(list(vars(w)), ["__module__"])
            del log[:]
            w = functools.update_wrapper(Reads(), wrapped)
            self.assertEqual(log, ["__dict__"])
            w = functools.update_wrapper(Slotted(), wrapped)
            self.assertEqual(w.__name__, "wrapped")
            self.assertNotIn("__name__", vars(w))
            self.assertEqual(w.__qualname__, "wrapped")
            with self.assertRaises(AttributeError):
                functools.update_wrapper(Bare(), wrapped)

    def test_a_class_that_gets_a_say_later(self):
        class Late(Plain):
            pass

        for _ in range(40):
            self.check(functools.update_wrapper(Late(), wrapped))
        log = []

        def setattr_(self, name, value):
            log.append(name)
            object.__setattr__(self, name, value)

        Late.__setattr__ = setattr_
        self.check(functools.update_wrapper(Late(), wrapped))
        self.assertEqual(len(log), 7)
        del Late.__setattr__
        Late.__doc__ = property(lambda self: "late")
        w = Late()
        with self.assertRaises(AttributeError):
            functools.update_wrapper(w, wrapped)
        self.assertEqual(list(vars(w)),
                         ["__module__", "__name__", "__qualname__"])

    def test_wrapped_that_raises(self):
        class Raises:
            __module__ = "m"

            @property
            def __doc__(self):
                raise LookupError("no doc")

        for _ in range(30):
            w = Plain()
            with self.assertRaises(LookupError):
                functools.update_wrapper(w, Raises())
            self.assertEqual(vars(w), {"__module__": "m"})


if __name__ == "__main__":
    unittest.main()
