"""weakref.ref, proxy and their classes seen from other threads, and
lru_cache keys built from weak references on several threads at once
(inspect.getattr_static's _shadowed_dict cache, which scikit-learn's
joblib worker threads reach through narwhals): one class and one cached
reference per referent for the process, as CPython has; plus bisect
with a builtin key in warm loops."""

import bisect
import functools
import inspect
import threading
import unittest
import weakref


class C:
    pass


def count(xs):
    return len(xs)


def on_thread(f):
    out = []
    errors = []

    def run():
        try:
            out.append(f())
        except BaseException as e:  # pragma: no cover - reported below
            errors.append(e)

    t = threading.Thread(target=run)
    t.start()
    t.join()
    if errors:
        raise errors[0]
    return out[0]


class WeakrefAcrossThreadsTest(unittest.TestCase):
    def test_ref_class_and_identity(self):
        c = C()
        r0 = weakref.ref(c)

        def probe():
            r = weakref.ref(c)
            return (r is r0, type(r) is weakref.ref, isinstance(r, weakref.ref),
                    type(r) is weakref.ReferenceType, r == r0, hash(r) == hash(r0))

        self.assertEqual(on_thread(probe), (True,) * 6)
        self.assertEqual(weakref.getweakrefcount(c), 1)

    def test_proxy_classes(self):
        c = C()

        def probe():
            p = weakref.proxy(c)
            q = weakref.proxy(count)
            return (type(p) is weakref.ProxyType, type(q) is weakref.CallableProxyType,
                    isinstance(p, weakref.ProxyTypes), q([1, 2]))

        self.assertEqual(on_thread(probe), (True, True, True, 2))

    def test_ref_made_first_on_a_thread(self):
        c = C()
        r1 = on_thread(lambda: weakref.ref(c))
        self.assertIs(weakref.ref(c), r1)
        self.assertIs(type(r1), weakref.ref)

    def test_callback_refs_stay_distinct(self):
        c = C()
        r0 = weakref.ref(c)
        r1 = on_thread(lambda: weakref.ref(c, lambda _: None))
        self.assertIsNot(r1, r0)
        self.assertEqual(r1, r0)


class WeakrefLruKeysAcrossThreadsTest(unittest.TestCase):
    def test_getattr_static_on_threads(self):
        classes = [type(f"K{i}", (object,), {"x": i}) for i in range(30)]
        errors = []

        def work(seed):
            try:
                for i in range(300):
                    k = classes[(i * seed) % 30]
                    if inspect.getattr_static(k(), "x") != (i * seed) % 30:
                        errors.append("wrong value")
            except Exception as e:
                errors.append(repr(e))

        threads = [threading.Thread(target=work, args=(s,)) for s in (1, 3, 7, 11)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(errors, [])

    def test_lru_of_ref_tuples(self):
        @functools.lru_cache(maxsize=8)
        def f(*refs):
            return tuple(r() for r in refs)

        objs = [C() for _ in range(12)]
        for i in range(400):
            a, b = objs[i % 12], objs[(i * 5) % 12]
            ra, rb = weakref.ref(a), weakref.ref(b)
            self.assertEqual(f(ra, rb), (a, b))
            self.assertEqual(on_thread(lambda: f(weakref.ref(a), weakref.ref(b))) if i % 50 == 0 else f(ra, rb), (a, b))


class BisectBuiltinKeyTest(unittest.TestCase):
    def test_keys(self):
        xs = [-1, 2, -3, 4, -5]
        words = ["a", "bb", "ccc"]
        for i in range(500):
            self.assertEqual(bisect.bisect_left(xs, 3, key=abs), 2)
            self.assertEqual(bisect.bisect_right(xs, 4, key=abs), 4)
            self.assertEqual(bisect.bisect_left(xs, 3, lo=1, hi=3, key=abs), 2)
            self.assertEqual(bisect.bisect(words, 2, key=len), 2)
            self.assertEqual(bisect.bisect_left(["A", "b", "C"], "b", key=str.lower), 1)
            ys = [1, 3]
            bisect.insort(ys, -2, key=abs)
            self.assertEqual(ys, [1, -2, 3])
        with self.assertRaises(TypeError):
            bisect.bisect_left([1, "a"], 1, key=abs)
        self.assertEqual(bisect.bisect_left([1, 2], 2, key=float), 1)


if __name__ == "__main__":
    unittest.main()
