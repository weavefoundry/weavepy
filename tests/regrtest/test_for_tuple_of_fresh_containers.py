"""Loops over a tuple built in place whose items are fresh lists or tuples.

When such a loop ends, the tuple and its items go. A list or tuple of
plain values frees nothing that could run code, but any other item (an
object with `__del__`, a list holding one) must still finalize at the
loop's end, as CPython finalizes it.
"""

import gc
import unittest


class Noisy:
    log = []

    def __init__(self, tag):
        self.tag = tag

    def __del__(self):
        Noisy.log.append(self.tag)


class ForTupleOfFreshContainers(unittest.TestCase):
    def test_plain_lists(self):
        total = 0
        for i in range(5000):
            for xs in ([1, 2], [i], (3, "a")):
                for x in xs:
                    if isinstance(x, int):
                        total += x
        self.assertEqual(total, 5000 * 6 + sum(range(5000)))

    def test_nested_comprehension(self):
        for i in range(5000):
            self.assertEqual([y for x in [[1, 2], [3]] for y in x], [1, 2, 3])
            self.assertEqual([y for x in ([i], (i + 1, 2.5)) for y in x],
                             [i, i + 1, 2.5])

    def test_enumerate_over_fresh_tuple(self):
        for _ in range(5000):
            got = [(i, len(x)) for i, x in enumerate(([1, 2], [3], ()))]
            self.assertEqual(got, [(0, 2), (1, 1), (2, 0)])

    def test_finalizers_run_at_loop_end(self):
        gc.disable()
        try:
            for i in range(3000):
                Noisy.log.clear()
                for xs in ([Noisy(i)], [1, 2]):
                    pass
                self.assertEqual(Noisy.log, [i])
                Noisy.log.clear()
                for x in (Noisy("a"), [1]):
                    pass
                del x
                self.assertEqual(Noisy.log, ["a"])
        finally:
            gc.enable()


if __name__ == "__main__":
    unittest.main()
