"""ContextVar.get, set and reset where contexts hold their variables in
different places.

The place a variable had last is tried first, so contexts that were filled in
another order, lost a variable, or hold many of them must still answer for the
variable that was asked for.
"""

import gc
import threading
import unittest
import weakref
from contextvars import Context, ContextVar, copy_context

ROUNDS = 1500


class Places(unittest.TestCase):
    def test_orders(self):
        vs = [ContextVar("v%d" % i) for i in range(6)]

        def fill(order):
            for i in order:
                vs[i].set("%d of %r" % (i, order))

        orders = [(0, 1, 2, 3, 4, 5), (5, 4, 3, 2, 1, 0), (2, 0, 4), (3,)]
        ctxs = []
        for order in orders:
            c = Context()
            c.run(fill, order)
            ctxs.append(c)

        def read():
            return [v.get(None) for v in vs]

        for _ in range(ROUNDS // 3):
            for order, c in zip(orders, ctxs):
                want = ["%d of %r" % (i, order) if i in order else None for i in range(6)]
                self.assertEqual(c.run(read), want)

    def test_reset_takes_away(self):
        a, b, c = (ContextVar(n, default=n) for n in "abc")

        def body():
            for i in range(ROUNDS):
                ta = a.set(i)
                tb = b.set(-i)
                tc = c.set([i])
                self.assertEqual((a.get(), b.get(), c.get()), (i, -i, [i]))
                a.reset(ta)
                self.assertEqual((a.get(), b.get(), c.get()), ("a", -i, [i]))
                self.assertNotIn(a, copy_context())
                c.reset(tc)
                self.assertEqual((a.get(), b.get(), c.get()), ("a", -i, "c"))
                b.reset(tb)
                self.assertEqual(len(copy_context()), 0)

        Context().run(body)

    def test_reset_puts_back(self):
        v = ContextVar("v")
        first = [1]

        def body():
            v.set(first)
            for i in range(ROUNDS):
                t = v.set(i)
                self.assertIs(t.old_value, first)
                u = v.set(-i)
                self.assertEqual(u.old_value, i)
                v.reset(u)
                self.assertEqual(v.get(), i)
                v.reset(t)
                self.assertIs(v.get(), first)

        copy_context().run(body)

    def test_a_copy_is_apart(self):
        v = ContextVar("v")
        w = ContextVar("w")

        def child(i):
            self.assertEqual(v.get(), i)
            v.set("child")
            w.set("child")
            return v.get()

        def body():
            for i in range(ROUNDS):
                v.set(i)
                self.assertEqual(copy_context().run(child, i), "child")
                self.assertEqual(v.get(), i)
                self.assertIsNone(w.get(None))
                with self.assertRaises(LookupError):
                    w.get()

        Context().run(body)

    def test_many_variables(self):
        vs = [ContextVar("v%d" % i) for i in range(200)]

        def body():
            for r in range(5):
                for i, v in enumerate(vs):
                    v.set((r, i))
                for i, v in enumerate(reversed(vs)):
                    self.assertEqual(v.get(), (r, 199 - i))

        Context().run(body)

    def test_new_variables_in_old_places(self):
        def body():
            for i in range(ROUNDS):
                v = ContextVar("v")
                self.assertIsNone(v.get(None))
                t = v.set(i)
                self.assertEqual(v.get(), i)
                v.reset(t)
                self.assertIsNone(v.get(None))

        Context().run(body)

    def test_threads(self):
        v = ContextVar("v", default="none")
        bad = []

        def body(n):
            if v.get() != "none":
                bad.append(v.get())
            for i in range(ROUNDS):
                v.set((n, i))
                if v.get() != (n, i):
                    bad.append(v.get())

        ts = [threading.Thread(target=Context().run, args=(body, n)) for n in range(4)]
        for t in ts:
            t.start()
        for t in ts:
            t.join()
        self.assertEqual(bad, [])
        self.assertEqual(v.get(), "none")

    def test_values_are_let_go(self):
        class Item:
            pass

        v = ContextVar("v")

        def body():
            for _ in range(300):
                x = Item()
                r = weakref.ref(x)
                v.set(x)
                v.get()
                del x
                self.assertIsNotNone(r())
                v.set(None)
                gc.collect(0)
                self.assertIsNone(r())

        Context().run(body)


if __name__ == "__main__":
    unittest.main()
