"""A `ScandirIterator`'s closed state, in hot compiled loops.

Closing an `os.scandir` iterator (`close()`, `__exit__`, exhaustion)
drops its entries and leaves nothing for its finalizer to do, so its death
runs no `__del__`; an iterator dropped open still warns, once. `for`
loops over it keep the iterator itself (its `__iter__` returns it) and
step it in place.
"""

import gc
import os
import shutil
import tempfile
import unittest
import warnings

N = 1500


class ScandirClosedStateTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.root = tempfile.mkdtemp()
        for name in ("a.txt", "b.txt", "c.py"):
            with open(os.path.join(cls.root, name), "w"):
                pass
        os.mkdir(os.path.join(cls.root, "sub"))
        cls.names = sorted(os.listdir(cls.root))

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.root)

    def collect_warnings(self, func):
        with warnings.catch_warnings(record=True) as caught:
            warnings.simplefilter("always", ResourceWarning)
            result = func()
            gc.collect()
        return result, [w for w in caught if issubclass(w.category, ResourceWarning)]

    def test_next_after_close(self):
        it = os.scandir(self.root)
        next(it)
        it.close()
        with self.assertRaises(StopIteration):
            next(it)
        self.assertEqual(list(it), [])
        it.close()

    def test_iter_returns_itself(self):
        with os.scandir(self.root) as it:
            self.assertIs(iter(it), it)

    def test_with_loops_do_not_warn(self):
        root = self.root

        def run():
            seen = None
            for _ in range(N):
                with os.scandir(root) as it:
                    seen = sorted(e.name for e in it)
            return seen

        seen, caught = self.collect_warnings(run)
        self.assertEqual(seen, self.names)
        self.assertEqual(caught, [])

    def test_bare_exhausted_loops_do_not_warn(self):
        root = self.root

        def run():
            files = 0
            for _ in range(N):
                for e in os.scandir(root):
                    files += e.is_file()
            return files

        files, caught = self.collect_warnings(run)
        self.assertEqual(files, 3 * N)
        self.assertEqual(caught, [])

    def test_break_without_close_warns(self):
        root = self.root

        def run():
            n = 0
            for _ in range(50):
                for e in os.scandir(root):
                    n += 1
                    break
            return n

        n, caught = self.collect_warnings(run)
        self.assertEqual(n, 50)
        self.assertEqual(len(caught), 50)

    def test_explicit_del(self):
        def open_then_del():
            it = os.scandir(self.root)
            next(it)
            it.__del__()
            # The explicit call warned and closed it: nothing more at death.
            del it

        _, caught = self.collect_warnings(open_then_del)
        self.assertEqual(len(caught), 1)

        def closed_then_del():
            it = os.scandir(self.root)
            it.close()
            it.__del__()
            del it

        _, caught = self.collect_warnings(closed_then_del)
        self.assertEqual(caught, [])

    def test_entries_survive_close(self):
        with os.scandir(self.root) as it:
            entries = list(it)
        self.assertEqual(sorted(e.name for e in entries), self.names)
        self.assertEqual(sum(e.is_dir() for e in entries), 1)


if __name__ == "__main__":
    unittest.main()
