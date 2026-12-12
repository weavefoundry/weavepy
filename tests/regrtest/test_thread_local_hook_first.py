"""`threading.local` reads where compiled code calls the native hook first.

An attribute site whose receiver is a `threading.local` (or a subclass)
calls the class's native `__getattribute__` ahead of the lanes for the
default lookup. Each case runs hot, through a local variable and through
a stack receiver, and must agree with CPython: the thread's own entry,
the class's attributes and properties when the namespace lacks the name,
the miss's `AttributeError`, and a `__getattr__` added later.
"""

import threading
import unittest

N = 3000


class Plain:
    def __init__(self):
        self.v = "plain"


class Sub(threading.local):
    kind = "class value"

    def __init__(self):
        self.v = "sub"

    @property
    def doubled(self):
        return self.v * 2

    def method(self):
        return "method " + self.v


def read_local(obj):
    out = None
    for _ in range(N):
        out = obj.v
    return out


holder = {}


def read_stack():
    out = None
    for _ in range(N):
        out = holder["obj"].v
    return out


class ThreadLocalHookFirstTests(unittest.TestCase):
    def test_entry_local_and_stack(self):
        loc = threading.local()
        loc.v = 7
        holder["obj"] = loc
        self.assertEqual(read_local(loc), 7)
        self.assertEqual(read_stack(), 7)

    def test_polymorphic_site(self):
        loc = threading.local()
        loc.v = "local"
        objs = [Plain(), loc, Sub(), Plain(), loc]

        def run():
            out = []
            for _ in range(N // 5):
                for o in objs:
                    out.append(o.v)
            return out[-5:]

        self.assertEqual(run(), ["plain", "local", "sub", "plain", "local"])

    def test_subclass_class_attributes(self):
        s = Sub()

        def run():
            out = None
            for _ in range(N):
                out = (s.kind, s.doubled, s.method(), s.v)
            return out

        self.assertEqual(run(), ("class value", "subsub", "method sub", "sub"))

    def test_entry_shadows_class_value(self):
        s = Sub()
        s.kind = "own"

        def run():
            out = None
            for _ in range(N):
                out = s.kind
            return out

        self.assertEqual(run(), "own")
        del s.kind
        self.assertEqual(run(), "class value")

    def test_miss_raises(self):
        loc = threading.local()

        def run():
            caught = 0
            for _ in range(N):
                try:
                    loc.missing
                except AttributeError:
                    caught += 1
            return caught

        self.assertEqual(run(), N)

    def test_other_thread_sees_its_own(self):
        loc = threading.local()
        loc.v = "main"
        seen = []

        def worker():
            loc.v = "worker"
            seen.append(read_local(loc))

        t = threading.Thread(target=worker)
        t.start()
        t.join()
        self.assertEqual(seen, ["worker"])
        self.assertEqual(read_local(loc), "main")

    def test_getattr_added_later(self):
        class Hooked(threading.local):
            pass

        h = Hooked()
        h.v = 1

        def run():
            out = None
            for _ in range(N):
                out = (h.v, getattr(h, "other", None))
            return out

        self.assertEqual(run(), (1, None))
        Hooked.__getattr__ = lambda self, name: "hooked " + name
        self.assertEqual(run(), (1, "hooked other"))
        del Hooked.__getattr__
        self.assertEqual(run(), (1, None))

    def test_dict_read(self):
        loc = threading.local()
        loc.a = 1

        def run():
            out = None
            for _ in range(N):
                out = loc.__dict__
            return out

        self.assertEqual(run(), {"a": 1})


if __name__ == "__main__":
    unittest.main()
