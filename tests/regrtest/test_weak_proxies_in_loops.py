"""Attributes read through weak proxies in loops that compile."""
import gc
import unittest
import weakref

N = 3000


class Plain:
    kind = "plain"

    def __init__(self, v):
        self.v = v

    def get(self):
        return self.v

    @property
    def twice(self):
        return self.v * 2


class Slotted:
    __slots__ = ("v", "__weakref__")

    def __init__(self, v):
        self.v = v


class Hooked:
    def __getattr__(self, name):
        if name == "missing":
            raise AttributeError(name)
        return name.upper()


class Holder:
    def __init__(self, target):
        self.p = weakref.proxy(target)


class ProxyReads(unittest.TestCase):
    def test_reads_of_every_kind(self):
        o = Plain(3)
        p = weakref.proxy(o)
        total = 0
        for i in range(N):
            total += p.v + p.twice + p.get() + len(p.kind)
        self.assertEqual(total, N * (3 + 6 + 3 + 5))

    def test_a_proxy_on_the_stack(self):
        o = Plain(4)
        h = Holder(o)
        total = 0
        for i in range(N):
            total += h.p.v
        self.assertEqual(total, 4 * N)

    def test_stores_are_seen(self):
        o = Plain(0)
        p = weakref.proxy(o)
        for i in range(N):
            o.v = i
            self.assertEqual(p.v, i)
            p.v = i + 1
            self.assertEqual(o.v, i + 1)

    def test_mixed_receivers_at_one_site(self):
        a, b, c = Plain(1), Slotted(2), Plain(3)
        things = [a, weakref.proxy(a), weakref.proxy(b), b, weakref.proxy(c)]
        total = 0
        for i in range(N):
            for t in things:
                total += t.v
        self.assertEqual(total, N * (1 + 1 + 2 + 2 + 3))

    def test_missing_names(self):
        o = Plain(1)
        p = weakref.proxy(o)
        h = Hooked()
        q = weakref.proxy(h)
        misses = 0
        for i in range(N):
            try:
                p.nothing
            except AttributeError:
                misses += 1
            try:
                q.missing
            except AttributeError:
                misses += 1
            self.assertEqual(q.name, "NAME")
        self.assertEqual(misses, 2 * N)

    def test_the_referent_dies_mid_loop(self):
        o = Plain(5)
        p = weakref.proxy(o)
        seen = died = 0
        for i in range(N):
            if i == N - 100:
                del o
                gc.collect()
            try:
                seen += p.v
            except ReferenceError:
                died += 1
        self.assertEqual((seen, died), (5 * (N - 100), 100))

    def test_a_read_that_kills_the_referent(self):
        box = []

        class Last:
            @property
            def go(self):
                box.clear()
                return 7

        got = []
        for i in range(300):
            box.append(Last())
            p = weakref.proxy(box[0])
            got.append(p.go)
            gc.collect(0)
            with self.assertRaises(ReferenceError):
                p.go
        self.assertEqual(got, [7] * 300)

    def test_references_of_a_subclass(self):
        class Ref(weakref.ref):
            pass

        o = Plain(9)
        r = Ref(o)
        r.extra = 1
        k = weakref.KeyedRef(o, None, "key")
        total = 0
        for i in range(N):
            total += r().v + k().v + r.extra
        self.assertEqual(total, 19 * N)
        r.__dict__.clear()
        self.assertEqual(k.key, "key")


if __name__ == "__main__":
    unittest.main()
