"""`xs[a:b] = ys` with literal bounds, which compile to one slice constant.

Every shape must splice as the general slice assignment does: negative and
omitted bounds, bounds past either end, a value that is the target list
itself, and values or targets the fast path leaves to the full handler.
"""

import unittest


class ListConstantSliceStore(unittest.TestCase):
    def test_bounds(self):
        for _ in range(100):
            a = list(range(8))
            a[2:5] = [0]
            self.assertEqual(a, [0, 1, 0, 5, 6, 7])
            a = list(range(8))
            a[-3:] = (9, 9)
            self.assertEqual(a, [0, 1, 2, 3, 4, 9, 9])
            a = list(range(8))
            a[:2] = []
            self.assertEqual(a, [2, 3, 4, 5, 6, 7])
            a = list(range(8))
            a[6:2] = ["x"]
            self.assertEqual(a, [0, 1, 2, 3, 4, 5, "x", 6, 7])
            a = list(range(4))
            a[10:20] = [1, 2]
            self.assertEqual(a, [0, 1, 2, 3, 1, 2])
            a = list(range(4))
            a[-10:1] = [7]
            self.assertEqual(a, [7, 1, 2, 3])
            a = list(range(4))
            a[:] = [5]
            self.assertEqual(a, [5])

    def test_value_is_target(self):
        for _ in range(100):
            a = [1, 2, 3]
            a[1:2] = a
            self.assertEqual(a, [1, 1, 2, 3, 3])

    def test_other_values_and_steps(self):
        for _ in range(100):
            a = list(range(6))
            a[1:3] = (x * 10 for x in range(3))
            self.assertEqual(a, [0, 0, 10, 20, 3, 4, 5])
            a = list(range(6))
            a[::2] = "abc"
            self.assertEqual(a, ["a", 1, "b", 3, "c", 5])
            a = list(range(6))
            a[1:3] = "xy"
            self.assertEqual(a, [0, "x", "y", 3, 4, 5])
            a = list(range(6))
            with self.assertRaises(TypeError):
                a[1:3] = 5
            self.assertEqual(a, list(range(6)))

    def test_removed_items_are_released(self):
        import gc
        import weakref

        class O:
            pass

        for _ in range(20):
            o = O()
            r = weakref.ref(o)
            a = [1, o, 2]
            del o
            a[1:2] = [3]
            gc.collect()
            self.assertIsNone(r())
            self.assertEqual(a, [1, 3, 2])

    def test_list_subclass_target(self):
        log = []

        class L(list):
            def __setitem__(self, k, v):
                log.append(k)
                super().__setitem__(k, v)

        a = L([1, 2, 3])
        a[0:1] = [9]
        self.assertEqual(a, [9, 2, 3])
        self.assertEqual(log, [slice(0, 1, None)])


if __name__ == "__main__":
    unittest.main()
