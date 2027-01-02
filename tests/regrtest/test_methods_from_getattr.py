"""Method calls whose method the receiver's ``__getattr__`` finds.

``obj.name(...)`` of a name only ``__getattr__`` answers, for hooks with
handlers and calls of their own, names that are unset ``__slots__`` members,
callables held in named tuples' fields, and hooks that raise.
"""

import unittest
from collections import namedtuple

ROUNDS = 400


class Listeners:
    __slots__ = ("name", "calls")

    def __init__(self, name):
        self.name = name
        self.calls = 0

    def __call__(self, *args):
        self.calls += 1
        return (self.name, args)


def table():
    return {name: Listeners(name) for name in ("before", "after")}


class Dispatch:
    def __init__(self):
        self.found = table()
        self.asked = []

    def __getattr__(self, name):
        self.asked.append(name)
        try:
            value = self.found[name]
        except KeyError:
            raise AttributeError(name) from None
        else:
            setattr(self, value.name, value)
            return value


class SlotBase:
    __slots__ = ("found", "asked", "__dict__")

    def __init__(self):
        self.found = table()
        self.asked = []

    __getattr__ = Dispatch.__getattr__


SlotDispatch = type("SlotDispatch", (SlotBase,),
                    {"__slots__": ["before", "after"]})


def run(d, x):
    first = d.before(x)
    second = d.after(x, 1)
    return first, second


class MethodLoads(unittest.TestCase):
    def check(self, cls):
        for i in range(ROUNDS):
            d = cls()
            self.assertEqual(run(d, i), (("before", (i,)), ("after", (i, 1))))
            self.assertEqual(run(d, i), (("before", (i,)), ("after", (i, 1))))
            self.assertEqual(d.asked, ["before", "after"])
            self.assertEqual(d.found["before"].calls, 2)

    def test_plain(self):
        self.check(Dispatch)

    def test_unset_slots(self):
        self.check(SlotDispatch)

    def test_slot_deleted_again(self):
        d = SlotDispatch()
        for i in range(ROUNDS):
            self.assertEqual(run(d, i)[0], ("before", (i,)))
            del d.before
        self.assertEqual(d.asked, ["before", "after"]
                         + ["before"] * (ROUNDS - 1))

    def test_dict_entry_under_a_slot(self):
        # The member comes first: what the __dict__ holds isn't seen.
        d = SlotDispatch()
        d.__dict__["before"] = lambda *a: "dict"
        for i in range(ROUNDS):
            self.assertEqual(run(d, i)[0], ("before", (i,)))
            del d.before

    def test_raises(self):
        def call(d):
            return d.missing(1)

        for cls in (Dispatch, SlotDispatch):
            for _ in range(ROUNDS):
                d = cls()
                with self.assertRaises(AttributeError) as caught:
                    call(d)
                self.assertEqual(caught.exception.args, ("missing",))
                self.assertEqual(caught.exception.name, "missing")
                self.assertIs(caught.exception.obj, d)
                self.assertEqual(d.asked, ["missing"])

    def test_receiver_only_the_load_holds(self):
        gone = []

        class Once:
            def __getattr__(self, name):
                try:
                    return [str.upper][len(name) - 4]
                except IndexError:
                    raise AttributeError(name)

            def __del__(self):
                gone.append(1)

        def call(text):
            return Once().loud(text)

        for i in range(ROUNDS):
            self.assertEqual(call("a"), "A")
            self.assertEqual(len(gone), i + 1)

    def test_class_gains_the_method(self):
        class Late:
            def __getattr__(self, name):
                return [lambda *a: "hook"][0 if name else 1]

        def call(obj):
            return obj.meth(1)

        obj = Late()
        for _ in range(ROUNDS):
            self.assertEqual(call(obj), "hook")
        Late.meth = lambda self, x: ("class", x)
        for _ in range(ROUNDS):
            self.assertEqual(call(obj), ("class", 1))
        obj.meth = lambda x: ("own", x)
        self.assertEqual(call(obj), ("own", 1))
        del Late.meth, obj.meth
        for _ in range(ROUNDS):
            self.assertEqual(call(obj), "hook")


class FieldsThatHoldCallables(unittest.TestCase):
    Check = namedtuple("Check", "key fn")

    def test_call(self):
        def call(check, *args):
            return check.fn(*args)

        def call1(check, x):
            return check.fn(x)

        Check = self.Check
        made = [Check(1, lambda x: ("one", x)), Check(2, len),
                Check(3, str.upper), Check(4, int)]
        want = [("one", "12"), 2, "12", 12]
        for _ in range(ROUNDS):
            self.assertEqual([call(c, "12") for c in made], want)
            self.assertEqual([call1(c, "12") for c in made], want)

    def test_subclass_overrides_the_field(self):
        class Sub(self.Check):
            def fn(self, x):
                return ("method", x, self.key)

        def call(check, x):
            return check.fn(x)

        plain, sub = self.Check(1, repr), Sub(2, repr)
        for _ in range(ROUNDS):
            self.assertEqual(call(plain, 5), "5")
            self.assertEqual(call(sub, 5), ("method", 5, 2))

    def test_not_callable(self):
        def call(check):
            return check.key(1)

        for _ in range(ROUNDS):
            with self.assertRaises(TypeError) as caught:
                call(self.Check(1, None))
            self.assertEqual(str(caught.exception),
                             "'int' object is not callable")

    def test_temporary_holds_the_callable(self):
        gone = []

        class Fn:
            def __call__(self, x):
                return x + 1

            def __del__(self):
                gone.append(1)

        def call(x):
            return self.Check(1, Fn()).fn(x)

        for i in range(ROUNDS):
            self.assertEqual(call(i), i + 1)
            self.assertEqual(len(gone), i + 1)


if __name__ == "__main__":
    unittest.main()
