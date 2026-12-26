"""setattr() through a property setter, list or tuple equality over
instances whose class defines __eq__, and calls of a class whose metaclass
defines __call__, warm enough to run in compiled code."""

import sys
import unittest


class Box:
    def __init__(self):
        self._v = 0
        self.log = []

    @property
    def v(self):
        return self._v

    @v.setter
    def v(self, x):
        self._v = x


class Logged:
    def __init__(self):
        self._v = 0
        self.seen = []

    @property
    def v(self):
        return self._v

    @v.setter
    def v(self, x):
        self.seen.append(x)
        self._v = x


class Checked:
    def __init__(self):
        self._v = 0

    @property
    def v(self):
        return self._v

    @v.setter
    def v(self, x):
        if x < 0:
            raise ValueError("negative")
        self._v = x


class ReadOnly:
    @property
    def v(self):
        return 1


class Item:
    def __init__(self, v):
        self.v = v

    def __eq__(self, other):
        return self.v == other.v


class Picky:
    def __init__(self, v):
        self.v = v

    def __eq__(self, other):
        if not isinstance(other, Picky):
            return NotImplemented
        return self.v == other.v


class Counting:
    calls = 0

    def __init__(self, v):
        self.v = v

    def __eq__(self, other):
        Counting.calls += 1
        return self.v == other.v


class Weird:
    def __init__(self, v):
        self.v = v

    def __eq__(self, other):
        return self.v


class SetterTests(unittest.TestCase):
    def test_setattr_runs_setter(self):
        b = Box()
        for i in range(3000):
            setattr(b, "v", i)
            self.assertEqual(b.v, i)
            self.assertEqual(b._v, i)
        self.assertNotIn("v", b.__dict__)

    def test_setter_with_heap_values(self):
        b = Box()
        for i in range(3000):
            val = [i, str(i)]
            setattr(b, "v", val)
            self.assertIs(b._v, val)
        del val
        self.assertEqual(b._v, [2999, "2999"])

    def test_setter_with_effects(self):
        b = Logged()
        for i in range(3000):
            setattr(b, "v", i)
        self.assertEqual(len(b.seen), 3000)
        self.assertEqual(b.seen[-1], 2999)
        self.assertEqual(b._v, 2999)

    def test_setter_raises(self):
        c = Checked()
        for i in range(3000):
            setattr(c, "v", i)
        with self.assertRaises(ValueError):
            setattr(c, "v", -1)
        self.assertEqual(c._v, 2999)

    def test_read_only_property(self):
        r = ReadOnly()
        for _ in range(3000):
            with self.assertRaises(AttributeError):
                setattr(r, "v", 2)

    def test_setter_replaced(self):
        class K:
            def __init__(self):
                self._v = 0

            @property
            def v(self):
                return self._v

            @v.setter
            def v(self, x):
                self._v = x

        k = K()
        for i in range(3000):
            setattr(k, "v", i)

        def other(self, x):
            self._v = -x

        K.v = K.v.setter(other)
        setattr(k, "v", 5)
        self.assertEqual(k._v, -5)

    def test_trace_sees_setter(self):
        b = Box()
        for i in range(3000):
            setattr(b, "v", i)
        seen = []

        def tracer(frame, event, arg):
            if event == "call":
                seen.append(frame.f_code.co_name)
            return None

        sys.settrace(tracer)
        try:
            setattr(b, "v", 7)
        finally:
            sys.settrace(None)
        self.assertIn("v", seen)
        self.assertEqual(b._v, 7)


class ItemEqTests(unittest.TestCase):
    def test_list_equal(self):
        a = [Item(1), Item(2)]
        b = [Item(1), Item(2)]
        c = [Item(1), Item(3)]
        for _ in range(3000):
            self.assertTrue(a == b)
            self.assertFalse(a == c)
            self.assertFalse(a != b)

    def test_tuple_equal(self):
        a = (Item(1), Item(2))
        b = (Item(1), Item(2))
        c = (Item(1), Item(3))
        for _ in range(3000):
            self.assertTrue(a == b)
            self.assertFalse(a == c)

    def test_not_implemented_falls_back(self):
        a = [Picky(1)]
        b = [Item(1)]
        for _ in range(3000):
            self.assertTrue([Picky(1)] == [Picky(1)])
        # Picky declines; Item's reflected __eq__ answers.
        self.assertTrue(a == b)

    def test_call_count(self):
        a = [Counting(i) for i in range(5)]
        b = [Counting(i) for i in range(5)]
        Counting.calls = 0
        for _ in range(1000):
            self.assertTrue(a == b)
        self.assertEqual(Counting.calls, 5000)
        b[2] = Counting(9)
        Counting.calls = 0
        self.assertFalse(a == b)
        self.assertEqual(Counting.calls, 3)

    def test_non_bool_result(self):
        a = [Weird(0), Weird(1)]
        b = [Weird(0), Weird(1)]
        for _ in range(3000):
            self.assertFalse(a == b)
            self.assertTrue([Weird(1)] == [Weird(1)])

    def test_trace_sees_eq(self):
        a = [Item(1)]
        b = [Item(1)]
        for _ in range(3000):
            a == b
        seen = []

        def tracer(frame, event, arg):
            if event == "call":
                seen.append(frame.f_code.co_name)
            return None

        sys.settrace(tracer)
        try:
            r = a == b
        finally:
            sys.settrace(None)
        self.assertTrue(r)
        self.assertIn("__eq__", seen)


class Singleton(type):
    def __call__(cls, *args, **kwargs):
        inst = cls.__dict__.get("_inst")
        if inst is None:
            inst = super().__call__(*args, **kwargs)
            cls._inst = inst
        return inst


class Counter(type):
    made = 0

    def __call__(cls, *args, **kwargs):
        Counter.made += 1
        return super().__call__(*args, **kwargs)


class ViaType(type):
    def __call__(cls, *args, **kwargs):
        return type.__call__(cls, *args, **kwargs)


class Swap(type):
    def __call__(cls, x):
        return ("swapped", cls.__name__, x)


class MetaCallTests(unittest.TestCase):
    def test_counting(self):
        class P(metaclass=Counter):
            def __init__(self, x, y=0):
                self.x = x
                self.y = y

        Counter.made = 0
        for i in range(3000):
            p = P(i, y=i + 1)
            self.assertEqual((p.x, p.y), (i, i + 1))
            q = P(i)
            self.assertEqual(q.y, 0)
        self.assertEqual(Counter.made, 6000)

    def test_singleton(self):
        class S(metaclass=Singleton):
            def __init__(self, v):
                self.v = v

        first = S(1)
        for i in range(3000):
            self.assertIs(S(i), first)
        self.assertEqual(first.v, 1)

    def test_type_call_form(self):
        class T(metaclass=ViaType):
            def __init__(self, x):
                self.x = x

        for i in range(3000):
            self.assertEqual(T(i).x, i)
            self.assertIsInstance(T(i), T)

    def test_replacing_call(self):
        class W(metaclass=Swap):
            pass

        for i in range(3000):
            self.assertEqual(W(i), ("swapped", "W", i))
        with self.assertRaises(TypeError):
            W()

    def test_metaclass_call_changes(self):
        class M(type):
            def __call__(cls, *a):
                return 1

        class C(metaclass=M):
            pass

        for _ in range(3000):
            self.assertEqual(C(), 1)

        def other(cls, *a):
            return 2

        M.__call__ = other
        self.assertEqual(C(), 2)
        del M.__call__
        self.assertIsInstance(C(), C)

    def test_errors(self):
        class C(metaclass=Counter):
            def __init__(self, x):
                self.x = x

        for i in range(3000):
            C(i)
        with self.assertRaises(TypeError):
            C()
        with self.assertRaises(TypeError):
            C(1, 2)


if __name__ == "__main__":
    unittest.main()
