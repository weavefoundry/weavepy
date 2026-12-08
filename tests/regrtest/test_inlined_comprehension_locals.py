"""PEP 709 inlined comprehensions save and restore a variable that
shadows the function's own, in loops long enough for every tier."""

import unittest

N = 3000


class InlinedComprehensionLocals(unittest.TestCase):
    def test_shadowed_local_restored(self):
        def f(n):
            x = "outer"
            total = 0
            for i in range(n):
                total += sum([x for x in (i, 1, 2)])
                assert x == "outer"
            return total, x

        self.assertEqual(f(N), (sum(range(N)) + 3 * N, "outer"))

    def test_unbound_stays_unbound(self):
        def f(n):
            if n < 0:
                y = 0
            for i in range(n):
                [y for y in (1, 2)]
            try:
                return y
            except UnboundLocalError:
                return "unbound"

        self.assertEqual(f(N), "unbound")

    def test_heap_values(self):
        class Box:
            died = 0

            def __del__(self):
                Box.died += 1

        def f(n):
            x = Box()
            keep = x
            for i in range(n):
                xs = [x for x in [Box(), Box()]]
                assert x is keep
                del xs
            return x is keep

        self.assertTrue(f(N))
        self.assertEqual(Box.died, 2 * N + 1)

    def test_exception_inside(self):
        def f(n):
            x = 5
            hits = 0
            for i in range(n):
                try:
                    [1 // (x - 2) for x in (3, 2)]
                except ZeroDivisionError:
                    hits += x == 5
            return hits

        self.assertEqual(f(N), N)

    def test_captured_variable(self):
        def f(n):
            x = 1
            out = []
            for i in range(n):
                fs = [lambda: x for x in (i, i + 1)]
                out.append(fs[1]())
            return x, out[-1], len(out)

        self.assertEqual(f(N), (1, N, N))

    def test_cell_shadowed(self):
        def f(n):
            x = "cell"
            g = lambda: x
            for i in range(n):
                [x for x in (1, 2)]
            return g(), x

        self.assertEqual(f(N), ("cell", "cell"))


if __name__ == "__main__":
    unittest.main()
