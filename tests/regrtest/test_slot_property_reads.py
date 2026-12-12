"""Property reads and unset `__slots__` members of slotted classes (as
`pathlib.PurePath` reads `self._tail` and `self._tail_cached`), and
functions that catch an exception and return, with their callers: getters
that run as calls, an unset member's `AttributeError` (with a `__getattr__`,
after the class changes, over subclasses' layouts), and frames a kept
traceback or `sys._getframe` reaches after the return; and modules a
class holds, read through the class (`cls.parser`)."""

import gc
import sys
import unittest
import weakref


class Cached:
    __slots__ = ("raw", "a", "b", "c")

    def __init__(self, raw):
        self.raw = raw

    @property
    def tail(self):
        try:
            return self.c
        except AttributeError:
            self.a, self.b, self.c = self._parse(self.raw)
            return self.c

    @classmethod
    def _parse(cls, raw):
        parts = [x for x in raw.split("/") if x]
        return "", "/", parts

    @property
    def name(self):
        tail = self.tail
        if not tail:
            return ""
        return tail[-1]


class SlotPropertyReads(unittest.TestCase):
    def test_property_over_property(self):
        for i in range(3000):
            p = Cached("/usr/lib/f%d.txt" % (i % 7))
            self.assertEqual(p.name, "f%d.txt" % (i % 7))
            self.assertEqual(p.name, "f%d.txt" % (i % 7))
            self.assertEqual(p.tail, ["usr", "lib", "f%d.txt" % (i % 7)])
        self.assertEqual(Cached("/").name, "")

    def test_getter_replaced(self):
        class P:
            __slots__ = ("x",)

            def __init__(self):
                self.x = 3

            @property
            def v(self):
                total = 0
                for i in range(self.x):
                    total += i
                return total

        def read(objs):
            return [o.v for o in objs]

        objs = [P() for _ in range(50)]
        for _ in range(100):
            self.assertEqual(read(objs), [3] * 50)
        P.v = property(lambda self: [self.x])
        self.assertEqual(read(objs)[:2], [[3], [3]])
        P.v = 7
        self.assertEqual(read(objs)[:2], [7, 7])
        del P.v
        with self.assertRaises(AttributeError):
            read(objs)

    def test_getter_raising_attribute_error_reaches_getattr(self):
        class G:
            __slots__ = ("n",)

            def __init__(self, n):
                self.n = n

            @property
            def v(self):
                for _ in range(2):
                    pass
                if self.n % 2:
                    raise AttributeError("odd")
                return self.n

            def __getattr__(self, name):
                return ("fallback", name)

        for i in range(2000):
            got = G(i).v
            self.assertEqual(got, ("fallback", "v") if i % 2 else i)

    def test_custom_getattribute_wins(self):
        class H:
            __slots__ = ()

            @property
            def v(self):
                for _ in range(2):
                    pass
                return "property"

        class K(H):
            __slots__ = ()

            def __getattribute__(self, name):
                if name == "v":
                    return "hook"
                return object.__getattribute__(self, name)

        def read(o):
            return o.v

        for i in range(2000):
            self.assertEqual(read(H()), "property")
            self.assertEqual(read(K()), "hook")


class UnsetSlotMisses(unittest.TestCase):
    def test_miss_then_set(self):
        class T:
            __slots__ = ("a",)

        for i in range(3000):
            t = T()
            try:
                t.a
            except AttributeError as e:
                self.assertIn("'a'", str(e))
                t.a = i
            self.assertEqual(t.a, i)

    def test_message_and_name(self):
        class T:
            __slots__ = ("member",)

        for _ in range(500):
            try:
                T().member
            except AttributeError as e:
                self.assertEqual(e.name, "member")
                self.assertIsInstance(e.obj, T)
                self.assertIn("member", str(e))
            else:
                self.fail("no AttributeError")

    def test_getattr_answers_unset_member(self):
        class T:
            __slots__ = ("a",)

        def read(t):
            try:
                return t.a
            except AttributeError:
                return "missing"

        for _ in range(1000):
            self.assertEqual(read(T()), "missing")
        T.__getattr__ = lambda self, name: "hook:" + name
        self.assertEqual(read(T()), "hook:a")
        del T.__getattr__
        self.assertEqual(read(T()), "missing")

    def test_member_replaced_by_class_attribute(self):
        class T:
            __slots__ = ("a",)

        member = T.__dict__["a"]

        def read(t):
            try:
                return t.a
            except AttributeError:
                return "missing"

        for _ in range(1000):
            self.assertEqual(read(T()), "missing")
        T.a = "class value"
        self.assertEqual(read(T()), "class value")
        T.a = member
        self.assertEqual(read(T()), "missing")
        t = T()
        t.a = 5
        self.assertEqual(read(t), 5)

    def test_subclass_layouts(self):
        class A:
            __slots__ = ("x",)

        class B(A):
            __slots__ = ("y",)

        class C(A):
            __slots__ = ("z", "y")

        def read_y(o):
            try:
                return o.y
            except AttributeError:
                return None

        for i in range(1500):
            b, c = B(), C()
            self.assertIsNone(read_y(b))
            self.assertIsNone(read_y(c))
            if i % 3 == 0:
                b.y = i
                c.y = -i
                self.assertEqual(read_y(b), i)
                self.assertEqual(read_y(c), -i)
            self.assertIsNone(read_y(A()))

    def test_deleted_member(self):
        class T:
            __slots__ = ("a",)

        def read(t):
            try:
                return t.a
            except AttributeError:
                return "missing"

        t = T()
        for i in range(1000):
            t.a = i
            self.assertEqual(read(t), i)
            del t.a
            self.assertEqual(read(t), "missing")

    def test_stack_receiver(self):
        class T:
            __slots__ = ("a",)

        hits = 0
        for i in range(2000):
            try:
                T().a
            except AttributeError:
                hits += 1
        self.assertEqual(hits, 2000)


kept = []


class Catcher:
    __slots__ = ("v",)

    def inner(self, keep):
        marker = "inner local"
        try:
            return self.v
        except AttributeError as e:
            if keep:
                kept.append(e)
            self.v = len(marker)
            return -1

    def outer(self, keep):
        outer_marker = "outer local"
        r = self.inner(keep)
        return r, outer_marker


class CatchAndReturn(unittest.TestCase):
    def test_returns(self):
        for i in range(3000):
            c = Catcher()
            self.assertEqual(c.outer(False), (-1, "outer local"))
            self.assertEqual(c.outer(False), (11, "outer local"))

    def test_kept_traceback_after_return(self):
        kept.clear()
        for i in range(500):
            c = Catcher()
            self.assertEqual(c.outer(i % 100 == 0), (-1, "outer local"))
        self.assertEqual(len(kept), 5)
        for e in kept:
            tb = e.__traceback__
            frame = tb.tb_frame
            self.assertEqual(frame.f_code.co_name, "inner")
            self.assertEqual(frame.f_locals["marker"], "inner local")
            self.assertIsNone(tb.tb_next)
        kept.clear()

    def test_kept_traceback_after_compiled_return(self):
        # Long enough for `inner` to be compiled: a kept exception's frame
        # still reads the locals the activation returned with.
        kept.clear()
        for i in range(12000):
            c = Catcher()
            self.assertEqual(c.outer(i % 1000 == 0), (-1, "outer local"))
        self.assertEqual(len(kept), 12)
        for e in kept:
            frame = e.__traceback__.tb_frame
            self.assertEqual(frame.f_code.co_name, "inner")
            self.assertEqual(frame.f_locals["marker"], "inner local")
            self.assertIs(frame.f_locals["keep"], True)
        kept.clear()

    def test_kept_traceback_frame_clear(self):
        # `frame.clear()` of a kept traceback's frame releases the locals
        # the activation returned with, interpreted or compiled.
        class Payload:
            zero = 0

        def catcher(payload, keep):
            try:
                return 1 // payload.zero
            except ZeroDivisionError as e:
                if keep:
                    kept.append(e)
                return -1

        def divide(payload):
            return 1 // payload.zero

        def outer_catcher(payload, keep):
            # (The handler's frame is the traceback's first of two.)
            try:
                return divide(payload)
            except ZeroDivisionError as e:
                if keep:
                    kept.append(e)
                return -1

        for f in (catcher, outer_catcher):
            kept.clear()
            refs = []
            for i in range(12000):
                keep = i == 0 or i % 1000 == 999
                payload = Payload()
                if keep:
                    refs.append(weakref.ref(payload))
                self.assertEqual(f(payload, keep), -1)
            del payload
            self.assertEqual(len(kept), 13)
            gc.collect()
            for e, ref in zip(kept, refs):
                tb = e.__traceback__
                self.assertIs(tb.tb_frame.f_locals["payload"], ref())
                while tb is not None:
                    tb.tb_frame.clear()
                    self.assertEqual(list(tb.tb_frame.f_locals), [])
                    tb = tb.tb_next
            gc.collect()
            self.assertEqual([ref() for ref in refs], [None] * 13)
            kept.clear()

    def test_frame_seen_in_handler(self):
        seen = []

        class F:
            __slots__ = ("v",)

            def inner(self):
                try:
                    return self.v
                except AttributeError:
                    f = sys._getframe()
                    seen.append((f.f_code.co_name, f.f_back.f_code.co_name))
                    return 0

            def outer(self):
                return self.inner() + 1

        for i in range(1000):
            self.assertEqual(F().outer(), 1)
        self.assertEqual(len(seen), 1000)
        self.assertEqual(seen[-1], ("inner", "outer"))

    def test_exception_context_in_handler(self):
        class E:
            __slots__ = ("v",)

            def inner(self):
                try:
                    return self.v
                except AttributeError:
                    try:
                        raise KeyError("k")
                    except KeyError as k:
                        return type(k.__context__).__name__

            def outer(self):
                return self.inner()

        for _ in range(1000):
            self.assertEqual(E().outer(), "AttributeError")
        self.assertIsNone(sys.exception())


class PropertySitesBeforeCompiling(unittest.TestCase):
    """A local receiver's property read at a site that cached the getter,
    in loops short enough to stay interpreted."""

    def test_instance_dict_entry_of_the_same_name(self):
        class P:
            @property
            def v(self):
                return "property"

        p = P()
        p.__dict__["v"] = "instance"
        for _ in range(300):
            self.assertEqual(p.v, "property")
        del P.v
        self.assertEqual(p.v, "instance")

    def test_property_replaced_and_restored(self):
        class P:
            @property
            def v(self):
                return 1

        prop = P.__dict__["v"]
        p = P()
        got = []
        for i in range(300):
            if i == 100:
                P.v = 2
            elif i == 200:
                P.v = prop
            got.append(p.v)
        self.assertEqual(got, [1] * 100 + [2] * 100 + [1] * 100)

    def test_two_classes_at_one_site(self):
        class A:
            @property
            def v(self):
                return "a"

        class B:
            def __init__(self):
                self.v = "b field"

        class C:
            @property
            def v(self):
                return "c"

        a, b, c = A(), B(), C()
        for _ in range(200):
            for o, want in ((a, "a"), (b, "b field"), (c, "c")):
                self.assertEqual(o.v, want)

    def test_getattribute_subclass(self):
        class P:
            @property
            def v(self):
                return "property"

        class Q(P):
            def __getattribute__(self, name):
                return "hook" if name == "v" else object.__getattribute__(self, name)

        p, q = P(), Q()
        for _ in range(300):
            self.assertEqual(p.v, "property")
            self.assertEqual(q.v, "hook")

    def test_getter_raises(self):
        class P:
            @property
            def v(self):
                raise KeyError("k")

        p = P()
        for _ in range(300):
            with self.assertRaises(KeyError):
                p.v


class ClassHeldModules(unittest.TestCase):
    def test_module_attribute_through_class(self):
        import posixpath
        import ntpath

        class Flavour:
            parser = posixpath

            @classmethod
            def seps(cls):
                return cls.parser.sep, cls.parser.altsep

        for _ in range(2000):
            self.assertEqual(Flavour.seps(), ("/", None))
        Flavour.parser = ntpath
        self.assertEqual(Flavour.seps(), ("\\", "/"))

        class Sub(Flavour):
            parser = posixpath

        for _ in range(500):
            self.assertEqual(Sub.seps(), ("/", None))
            self.assertEqual(Flavour.seps(), ("\\", "/"))


if __name__ == "__main__":
    unittest.main()
