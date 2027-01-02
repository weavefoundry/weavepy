"""`object.__getattribute__(obj, "__dict__")` in compiled code answers
with the instance's own dict where the class keeps the default member,
and everything else (slots, an overriding descriptor, a native payload)
still takes the full lookup; `isinstance` against runtime-checkable
protocols, which reaches it through `inspect.getattr_static`, keeps its
answers."""

import inspect
import typing
import unittest

N = 3000


class Plain:
    def __init__(self):
        self.a = 1


class Slotted:
    __slots__ = ("a",)

    def __init__(self):
        self.a = 1


class DictProperty:
    @property
    def __dict__(self):
        return {"fake": True}


class OwnGetattribute:
    def __init__(self):
        self.a = 1

    def __getattribute__(self, name):
        if name == "__dict__":
            return {"hidden": True}
        return object.__getattribute__(self, name)


class DictSub(dict):
    pass


def read_dict(o):
    return object.__getattribute__(o, "__dict__")


@typing.runtime_checkable
class Closable(typing.Protocol):
    def close(self): ...


@typing.runtime_checkable
class Sized2(typing.Protocol):
    size: int

    def close(self): ...


class Closer:
    def close(self):
        pass


class SizedCloser:
    def __init__(self):
        self.size = 3

    def close(self):
        pass


class Neither:
    pass


class GetattributeDictTests(unittest.TestCase):
    def test_plain_instance_dict_is_live(self):
        o = Plain()
        for _ in range(N):
            d = read_dict(o)
        self.assertIs(d, o.__dict__)
        d["b"] = 2
        self.assertEqual(o.b, 2)
        o.c = 3
        self.assertEqual(read_dict(o), {"a": 1, "b": 2, "c": 3})

    def test_slotted_raises(self):
        o = Slotted()
        for _ in range(N // 10):
            with self.assertRaises(AttributeError):
                read_dict(o)

    def test_property_named_dict(self):
        o = DictProperty()
        for _ in range(N // 10):
            self.assertEqual(read_dict(o), {"fake": True})

    def test_own_getattribute_bypassed(self):
        o = OwnGetattribute()
        for _ in range(N // 10):
            self.assertEqual(read_dict(o), {"a": 1})
        self.assertEqual(o.__dict__, {"hidden": True})

    def test_dict_subclass_instance(self):
        o = DictSub(x=1)
        o.attr = 5
        for _ in range(N // 10):
            self.assertEqual(read_dict(o), {"attr": 5})

    def test_getattr_static(self):
        o = Plain()
        for _ in range(N // 10):
            self.assertEqual(inspect.getattr_static(o, "a"), 1)
            with self.assertRaises(AttributeError):
                inspect.getattr_static(o, "missing")


class ProtocolCheckTests(unittest.TestCase):
    def test_method_protocol(self):
        c, n = Closer(), Neither()
        for _ in range(N // 10):
            self.assertTrue(isinstance(c, Closable))
            self.assertFalse(isinstance(n, Closable))

    def test_data_protocol(self):
        s, c = SizedCloser(), Closer()
        for _ in range(N // 10):
            self.assertTrue(isinstance(s, Sized2))
            self.assertFalse(isinstance(c, Sized2))

    def test_attribute_added_later(self):
        c = Closer()
        self.assertFalse(isinstance(c, Sized2))
        c.size = 1
        self.assertTrue(isinstance(c, Sized2))
        del c.size
        self.assertFalse(isinstance(c, Sized2))


if __name__ == "__main__":
    unittest.main()
