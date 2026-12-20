"""Exception instances made and dropped in hot loops: each new exception
starts with only its own arguments, whatever exception died before it
(raised and chained ones, ones with notes or extra attributes, other
families' fields)."""

import unittest

N = 3000


class E1(Exception):
    pass


class E2(Exception):
    def __init__(self, msg, code):
        super().__init__(msg)
        self.code = code


class E3(ValueError):
    def __init__(self, *args, **kw):
        super().__init__(*args, **kw)
        self.extra = None


class Stop(StopIteration):
    def __init__(self, *args):
        super().__init__(*args)


class Slotted(Exception):
    __slots__ = ("x",)


def check_fresh(test, e, args):
    test.assertEqual(e.args, args)
    test.assertIsNone(e.__traceback__)
    test.assertIsNone(e.__context__)
    test.assertIsNone(e.__cause__)
    test.assertFalse(e.__suppress_context__)
    test.assertFalse(hasattr(e, "__notes__"))
    test.assertEqual(vars(e), {})


class ReuseTest(unittest.TestCase):
    def test_after_raised_and_chained(self):
        for i in range(N):
            try:
                try:
                    raise E1("inner", i)
                except E1 as inner:
                    raise E1("outer") from inner
            except E1 as e:
                e.add_note("note")
                e.extra = i
            x = E1("m")
        check_fresh(self, x, ("m",))
        self.assertEqual(str(x), "m")

    def test_after_other_families(self):
        for i in range(N):
            a = StopIteration(i)
            b = AttributeError("a", name="n", obj=i)
            c = OSError(2, "missing", "f")
            del a, b, c
            x = E1()
            y = E1(i, "two")
        check_fresh(self, x, ())
        check_fresh(self, y, (N - 1, "two"))
        self.assertEqual(str(x), "")
        self.assertFalse(hasattr(x, "value"))
        self.assertFalse(hasattr(x, "name"))

    def test_builtin_classes(self):
        for i in range(N):
            e = ValueError("v", i)
            k = KeyError(i)
            s = StopIteration(i)
        check_fresh(self, e, ("v", N - 1))
        self.assertEqual(k.args, (N - 1,))
        self.assertEqual(s.value, N - 1)

    def test_custom_init(self):
        for i in range(N):
            e = E2("m", i)
        self.assertEqual(e.args, ("m",))
        self.assertEqual(e.code, N - 1)
        self.assertIsNone(e.__traceback__)

    def test_spread_init(self):
        for i in range(N):
            e = E3("m", i)
            f = E3()
            st = Stop(i, "x")
            z = Stop()
        self.assertEqual(e.args, ("m", N - 1))
        self.assertIsNone(e.extra)
        self.assertEqual(f.args, ())
        self.assertEqual(st.value, N - 1)
        self.assertEqual(st.args, (N - 1, "x"))
        self.assertIsNone(z.value)
        for i in range(100):
            with self.assertRaises(TypeError):
                E3("m", x=1)

    def test_reinit(self):
        for i in range(N):
            e = E1("a", "b")
            BaseException.__init__(e, i)
            e.__init__(i, i)
        self.assertEqual(e.args, (N - 1, N - 1))

    def test_heap_arguments(self):
        for i in range(N):
            items = [i]
            e = E1(items, {"k": i})
        self.assertEqual(e.args, ([N - 1], {"k": N - 1}))

    def test_after_plain_instances(self):
        class P:
            pass

        for i in range(N):
            p = P()
            p.a = i
            del p
            e = E1(i)
        check_fresh(self, e, (N - 1,))

    def test_slotted_subclass(self):
        for i in range(N):
            e = Slotted("s")
            e.x = i
        self.assertEqual(e.args, ("s",))
        self.assertEqual(e.x, N - 1)
        f = Slotted()
        self.assertFalse(hasattr(f, "x"))
        self.assertEqual(f.args, ())

    def test_raise_and_catch(self):
        seen = 0
        for i in range(N):
            try:
                raise E1(i)
            except E1 as e:
                if e.args == (i,) and e.__context__ is None:
                    seen += 1
        self.assertEqual(seen, N)


if __name__ == "__main__":
    unittest.main()
