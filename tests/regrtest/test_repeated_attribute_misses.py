"""A read that misses the same name on the same class again and again (a
`try`/`except AttributeError` cache, as `pathlib` keeps) keeps CPython's
results after the class or the instance changes: a class attribute, a
property or a `__getattr__` added later answers, an instance that gained
the name reads it, a renamed class names itself in the message, and every
error keeps its own `name` and `obj`."""
import unittest


class Plain:
    pass


class Slotted:
    __slots__ = ("_t",)


def read(o):
    try:
        return o._t
    except AttributeError as e:
        return ("miss", str(e), e.name, e.obj is o)


def cached(o):
    try:
        return o._t
    except AttributeError:
        o._t = len(type(o).__name__)
        return ("set", o._t)


class RepeatedMissTest(unittest.TestCase):
    def test_messages_and_fields(self):
        # (An unset slot names its class by its fully qualified name.)
        mod = "" if __name__ == "__main__" else __name__ + "."
        for cls, qual in ((Plain, "Plain"), (Slotted, mod + "Slotted")):
            objs = [cls() for _ in range(3000)]
            for o in objs:
                self.assertEqual(
                    read(o), ("miss", "'%s' object has no attribute '_t'" % qual, "_t", True)
                )

    def test_instance_gains_name(self):
        out = []
        for i in range(3000):
            o = Plain()
            if i % 7 == 0:
                o._t = i
            out.append(read(o))
        for i, r in enumerate(out):
            if i % 7 == 0:
                self.assertEqual(r, i)
            else:
                self.assertEqual(r[0], "miss")

    def test_cache_idiom(self):
        for cls in (Plain, Slotted):
            for _ in range(3000):
                o = cls()
                self.assertEqual(cached(o), ("set", len(cls.__name__)))
                self.assertEqual(cached(o), len(cls.__name__))

    def test_class_changes(self):
        class C:
            pass
        objs = [C() for _ in range(2000)]
        for o in objs:
            self.assertEqual(read(o)[0], "miss")
        C._t = "class"
        for o in objs:
            self.assertEqual(read(o), "class")
        del C._t
        for o in objs:
            self.assertEqual(read(o)[0], "miss")
        C._t = property(lambda self: "prop")
        for o in objs:
            self.assertEqual(read(o), "prop")
        del C._t
        C.__getattr__ = lambda self, name: "hook:" + name
        for o in objs:
            self.assertEqual(read(o), "hook:_t")
        del C.__getattr__
        C.__name__ = "Renamed"
        for o in objs:
            self.assertEqual(read(o)[1], "'Renamed' object has no attribute '_t'")
        C.__name__ = "Again"
        for o in objs:
            self.assertEqual(read(o)[1], "'Again' object has no attribute '_t'")

    def test_other_names_same_site(self):
        class A:
            pass
        class AB:
            pass
        for i in range(3000):
            o = A() if i % 2 else AB()
            r = read(o)
            self.assertEqual(r[1], "'%s' object has no attribute '_t'" % type(o).__name__)

    def test_errors_are_distinct(self):
        errs = []
        for _ in range(100):
            try:
                Plain()._t
            except AttributeError as e:
                errs.append(e)
        self.assertEqual(len({id(e) for e in errs}), 100)
        self.assertTrue(all(e.args == ("'Plain' object has no attribute '_t'",) for e in errs))


if __name__ == "__main__":
    unittest.main()
