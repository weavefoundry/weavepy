"""Lanes found by the i102 sweep: `getattr` of a class value, the end of a
`for k, v in d.items()` loop, and `dict.setdefault`."""

import unittest

N = 300


class GetattrClassValueTests(unittest.TestCase):
    def test_class_value_then_shadowed(self):
        class K:
            a = 1

            def m(self):
                return "m"

        for _ in range(N):
            k = K()
            self.assertEqual(getattr(k, "a"), 1)
            self.assertEqual(getattr(k, "a", 5), 1)
            self.assertTrue(hasattr(k, "a"))
            self.assertEqual(getattr(k, "m")(), "m")
            self.assertTrue(hasattr(k, "m"))
            k.a = 2
            self.assertEqual(getattr(k, "a"), 2)
            k.m = lambda: "own"
            self.assertEqual(getattr(k, "m")(), "own")
            del k.a
            self.assertEqual(getattr(k, "a"), 1)

    def test_class_value_changes(self):
        class K:
            a = 1

        k = K()
        for i in range(N):
            K.a = i
            self.assertEqual(getattr(k, "a"), i)
        K.a = (1, 2)
        self.assertEqual(getattr(k, "a"), (1, 2))
        K.a = property(lambda self: "prop")
        self.assertEqual(getattr(k, "a"), "prop")
        del K.a
        self.assertEqual(getattr(k, "a", "dflt"), "dflt")
        with self.assertRaises(AttributeError):
            getattr(k, "a")

    def test_bound_method_identity(self):
        class K:
            def m(self):
                return self

        k = K()
        for _ in range(N):
            b = getattr(k, "m")
            self.assertIs(b.__self__, k)
            self.assertIs(b(), k)
            self.assertIs(b.__func__, K.m)

    def test_many_instances_split_layout(self):
        class K:
            a = "cls"

        ks = [K() for _ in range(8)]
        for j, k in enumerate(ks):
            if j % 2:
                k.a = j
            k.b = j
        for _ in range(N):
            self.assertEqual([getattr(k, "a") for k in ks],
                             ["cls", 1, "cls", 3, "cls", 5, "cls", 7])
            self.assertEqual([getattr(k, "b") for k in ks], list(range(8)))


class DictItemsLoopEndTests(unittest.TestCase):
    def test_items_loop(self):
        d = {"a": 1, "b": 2, "c": 3, "d": 4}
        for _ in range(N):
            t = 0
            for k, v in d.items():
                t += v
            self.assertEqual(t, 10)
            self.assertEqual([k for k, v in d.items()], ["a", "b", "c", "d"])

    def test_shared_iterator_stays_exhausted(self):
        for _ in range(N):
            d = {"a": 1, "b": 2}
            it = iter(d.items())
            got = []
            for k, v in it:
                got.append(k)
            self.assertEqual(got, ["a", "b"])
            d["c"] = 3
            self.assertEqual(list(it), [])
            with self.assertRaises(StopIteration):
                next(it)

    def test_size_change_raises(self):
        for _ in range(N // 10):
            d = {"a": 1, "b": 2}
            with self.assertRaises(RuntimeError):
                for k, v in d.items():
                    d[k + "x"] = v

    def test_temporary_dict_and_finalizers(self):
        freed = []

        class V:
            def __del__(self):
                freed.append(1)

        for _ in range(N // 10):
            freed.clear()
            n = 0
            for k, v in {"a": V(), "b": V()}.items():
                n += 1
            del v
            self.assertEqual(n, 2)
            self.assertEqual(len(freed), 2)

    def test_empty_and_subclass(self):
        class D(dict):
            pass

        for _ in range(N):
            for k, v in {}.items():
                self.fail("empty")
            self.assertEqual([(k, v) for k, v in D(x=1, y=2).items()],
                             [("x", 1), ("y", 2)])


class SetdefaultTests(unittest.TestCase):
    def test_grouping(self):
        for _ in range(N):
            d = {}
            for k in ("a", "b", "a", "c"):
                d.setdefault(k, []).append(1)
            self.assertEqual(d, {"a": [1, 1], "b": [1], "c": [1]})
            self.assertIsNone(d.setdefault("z"))
            self.assertIn("z", d)
            self.assertEqual(d.setdefault(1, 2), 2)
            self.assertEqual(d.setdefault(1.0, 3), 2)

    def test_subclass_and_iteration_guard(self):
        class D(dict):
            def __missing__(self, k):
                raise AssertionError("not called")

        for _ in range(N):
            d = D()
            self.assertEqual(d.setdefault("k", 5), 5)
            self.assertEqual(d.setdefault("k", 6), 5)
        d = {"a": 1}
        with self.assertRaises(RuntimeError):
            for k in d:
                d.setdefault(k + "x", 0)

    def test_unhashable_and_eq_hooks(self):
        class K:
            def __hash__(self):
                return 1

            def __eq__(self, o):
                return isinstance(o, K)

        for _ in range(N // 10):
            d = {}
            with self.assertRaises(TypeError):
                d.setdefault([], 1)
            self.assertEqual(d.setdefault(K(), "x"), "x")
            self.assertEqual(d.setdefault(K(), "y"), "x")


if __name__ == "__main__":
    unittest.main()
