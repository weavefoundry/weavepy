"""Stores through a property's Python setter from loops hot enough to
be compiled.

Compiled code runs such a setter's body in line. These loops check what
it stores for each shape of receiver and value, that a setter that
raises, returns a value, leaves for a call or is replaced behaves as a
call of it would, and that tracebacks and finalizers see the same
things.
"""

import sys
import traceback
import unittest


class P:
    def __init__(self):
        self._x = 0
        self._y = 0
        self.log = []

    @property
    def x(self):
        return self._x

    @x.setter
    def x(self, v):
        self._x = v

    @property
    def y(self):
        return self._y

    @y.setter
    def y(self, v):
        if v < 0:
            raise ValueError("negative: %d" % v)
        self._y = v

    @property
    def z(self):
        return self.log[-1]

    @z.setter
    def z(self, v):
        self.log.append(v)
        return v


class S:
    __slots__ = ("_x", "n")

    def __init__(self):
        self._x = 0
        self.n = 0

    @property
    def x(self):
        return self._x

    @x.setter
    def x(self, v):
        self._x = v
        self.n += 1


class Sub(P):
    @P.x.setter
    def x(self, v):
        self._x = v * 2


G = P()


def store_local(p, n):
    for i in range(n):
        p.x = i
    return p._x


def store_global(n):
    for i in range(n):
        G.x = i
    return G._x


def store_element(ps, n):
    k = len(ps)
    for i in range(n):
        ps[i % k].x = i
    return [p._x for p in ps]


def store_expression(p, n):
    for i in range(n):
        p.x = [i, i + 1]
    return p._x


def store_call_result(p, n):
    for i in range(n):
        p.x = str(i)
    return p._x


def store_attr_chain(holder, n):
    for i in range(n):
        holder.p.x = i * 0.5
    return holder.p._x


def store_checked(p, values):
    done = 0
    for v in values:
        p.y = v
        done += 1
    return done


def store_logged(p, n):
    for i in range(n):
        p.z = i
    return len(p.log)


def store_augmented(p, n):
    for i in range(n):
        p.x += 2
    return p._x


class Holder:
    def __init__(self, p):
        self.p = p


class Stores(unittest.TestCase):
    def test_local_receiver(self):
        p = P()
        for _ in range(3):
            self.assertEqual(store_local(p, 3000), 2999)
        self.assertEqual(p.x, 2999)

    def test_global_receiver(self):
        for _ in range(3):
            self.assertEqual(store_global(3000), 2999)

    def test_list_element_receiver(self):
        ps = [P() for _ in range(7)]
        got = store_element(ps, 7000)
        self.assertEqual(got, [6993 + k for k in range(7)])

    def test_fresh_values(self):
        p = P()
        self.assertEqual(store_expression(p, 3000), [2999, 3000])
        self.assertEqual(store_call_result(p, 3000), "2999")
        self.assertEqual(store_attr_chain(Holder(p), 3000), 1499.5)

    def test_augmented(self):
        p = P()
        self.assertEqual(store_augmented(p, 3000), 6000)
        self.assertEqual(store_augmented(p, 10), 6020)

    def test_slotted_receiver(self):
        s = S()
        self.assertEqual(store_local(s, 3000), 2999)
        self.assertEqual(s.n, 3000)

    def test_setter_that_calls_and_returns(self):
        p = P()
        self.assertEqual(store_logged(p, 3000), 3000)
        self.assertEqual(p.log[:3] + p.log[-2:], [0, 1, 2, 2998, 2999])
        self.assertEqual(p.z, 2999)

    def test_receivers_of_several_classes(self):
        ps = [P(), Sub(), S(), P(), Sub()]
        got = store_element(ps, 5000)
        self.assertEqual(got, [4995, 4996 * 2, 4997, 4998, 4999 * 2])


class Raising(unittest.TestCase):
    def test_setter_raises_after_warm_up(self):
        p = P()
        self.assertEqual(store_checked(p, range(3000)), 3000)
        try:
            store_checked(p, [1, 2, -3, 4])
        except ValueError as e:
            self.assertEqual(str(e), "negative: -3")
            names = [f.name for f in traceback.extract_tb(e.__traceback__)]
        else:
            self.fail("no ValueError")
        self.assertEqual(names[-2:], ["store_checked", "y"])
        self.assertEqual(p._y, 2)
        self.assertEqual(store_checked(p, range(5)), 5)

    def test_wrong_value_type(self):
        p = P()
        self.assertEqual(store_checked(p, range(3000)), 3000)
        with self.assertRaises(TypeError):
            store_checked(p, [1, "two", 3])
        self.assertEqual(p._y, 1)

    def test_receiver_of_another_kind(self):
        p = P()
        self.assertEqual(store_local(p, 3000), 2999)
        with self.assertRaises(AttributeError):
            store_local(object(), 1)
        with self.assertRaises(AttributeError):
            store_local(None, 1)

        class Plain:
            pass

        q = Plain()
        with self.assertRaises(AttributeError):
            store_local(q, 2)
        self.assertEqual(q.x, 1)


class Changing(unittest.TestCase):
    def make(self):
        class C:
            def __init__(self):
                self._v = 0
                self.calls = 0

            @property
            def v(self):
                return self._v

            @v.setter
            def v(self, value):
                self._v = value

        def run(c, n):
            for i in range(n):
                c.v = i
            return c._v

        return C, run

    def test_setter_replaced_on_the_class(self):
        C, run = self.make()
        c = C()
        self.assertEqual(run(c, 3000), 2999)

        def other(self, value):
            self._v = -value

        C.v = C.v.setter(other)
        self.assertEqual(run(c, 5), -4)
        self.assertEqual(run(c, 3000), -2999)

    def test_property_replaced_by_plain_attribute(self):
        C, run = self.make()
        c = C()
        self.assertEqual(run(c, 3000), 2999)
        del C.v
        self.assertEqual(run(c, 4), 2999)
        self.assertEqual(c.v, 3)

    def test_property_reinitialized(self):
        C, run = self.make()
        c = C()
        self.assertEqual(run(c, 3000), 2999)
        seen = []
        prop = C.__dict__["v"]
        prop.__init__(prop.fget, lambda self, value: seen.append(value))
        self.assertEqual(run(c, 3), 2999)
        self.assertEqual(seen, [0, 1, 2])

    def test_setter_code_swapped(self):
        C, run = self.make()
        c = C()
        self.assertEqual(run(c, 3000), 2999)

        def doubled(self, value):
            self._v = value * 2

        C.__dict__["v"].fset.__code__ = doubled.__code__
        self.assertEqual(run(c, 6), 10)

    def test_setattr_hook_added(self):
        C, run = self.make()
        c = C()
        self.assertEqual(run(c, 3000), 2999)
        seen = []

        def hook(self, name, value):
            seen.append((name, value))

        C.__setattr__ = hook
        self.assertEqual(run(c, 2), 2999)
        self.assertEqual(seen, [("v", 0), ("v", 1)])
        del C.__setattr__
        self.assertEqual(run(c, 2), 1)

    def test_class_reassigned(self):
        C, run = self.make()

        class D(C):
            @C.v.setter
            def v(self, value):
                self._v = value + 100

        c = C()
        self.assertEqual(run(c, 3000), 2999)
        c.__class__ = D
        self.assertEqual(run(c, 3), 102)
        c.__class__ = C
        self.assertEqual(run(c, 3), 2)


class Observed(unittest.TestCase):
    def test_displaced_value_is_finalized_at_the_store(self):
        log = []

        class V:
            def __init__(self, n):
                self.n = n

            def __del__(self):
                log.append(self.n)

        p = P()

        def run(n):
            for i in range(n):
                p.x = V(i)
                if len(log) != i:
                    return ("late", i, len(log))
            return "ok"

        self.assertEqual(run(3000), "ok")
        p.x = None
        self.assertEqual(log[-1], 2999)

    def test_setter_sees_its_caller(self):
        class F:
            def __init__(self):
                self.names = set()

            @property
            def v(self):
                return 0

            @v.setter
            def v(self, value):
                if value % 1000 == 999:
                    self.names.add(sys._getframe(1).f_code.co_name)
                    self.names.add(sys._getframe(0).f_code.co_name)

        def driver(f, n):
            for i in range(n):
                f.v = i

        f = F()
        driver(f, 4000)
        self.assertEqual(f.names, {"driver", "v"})

    def test_traced_stores(self):
        p = P()
        self.assertEqual(store_local(p, 3000), 2999)
        calls = []

        def tracer(frame, event, arg):
            if event == "call":
                calls.append(frame.f_code.co_name)
            return None

        sys.settrace(tracer)
        try:
            store_local(p, 3)
        finally:
            sys.settrace(None)
        self.assertEqual(calls, ["store_local", "x", "x", "x"])
        self.assertEqual(store_local(p, 5), 4)

    def test_deep_recursion_through_a_setter(self):
        class R:
            def __init__(self):
                self.depth = 0

            @property
            def v(self):
                return self.depth

            @v.setter
            def v(self, n):
                self.depth = n
                if n > 0:
                    self.v = n - 1

        r = R()
        for _ in range(300):
            r.v = 20
        self.assertEqual(r.depth, 0)
        with self.assertRaises(RecursionError):
            r.v = 10**6
        r.v = 5
        self.assertEqual(r.depth, 0)


if __name__ == "__main__":
    unittest.main()
