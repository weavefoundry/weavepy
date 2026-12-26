"""A read that has met many classes, then one class for a while.

The place it remembers for that class has to be the class's own, not one
from the dictionary of an instance laid out another way.
"""

import unittest


def make(i):
    class Item:
        _error = None
        _state = "new"

        def __init__(self):
            self.a = i

        def finish(self):
            self._state = "done"

        def fail(self, error):
            self._error = error
            self._state = "failed"

    Item.__name__ = "Item%d" % i
    return Item


def error_of(item):
    return item._error


def state_of(item):
    return item._state


class SettledSites(unittest.TestCase):
    def check(self, prepare):
        classes = [make(i) for i in range(12)]
        problem = KeyError("x")
        # Many classes at one site.
        for _ in range(40):
            for cls in classes:
                item = cls()
                item.fail(problem)
                self.assertIs(error_of(item), problem)
                self.assertEqual(state_of(item), "failed")
        for cls in classes:
            # Instances whose names went in in another order, read where
            # the site has met many classes.
            for n in range(20):
                item = prepare(cls, problem)
                self.assertIs(error_of(item), problem)
                self.assertEqual(state_of(item), "failed")
                error_of(classes[n % 12]())
            # Then a long run of one class, whose own instances hold the
            # state and no error.
            for _ in range(100):
                item = cls()
                item.finish()
                self.assertIsNone(error_of(item))
                self.assertEqual(state_of(item), "done")
            for _ in range(100):
                item = cls()
                item.fail(problem)
                self.assertIs(error_of(item), problem)
                self.assertEqual(state_of(item), "failed")

    def test_dictionary_replaced(self):
        def prepare(cls, problem):
            item = cls()
            item.__dict__ = {"_error": problem, "a": 1, "_state": "failed"}
            return item

        self.check(prepare)

    def test_dictionary_reordered(self):
        def prepare(cls, problem):
            item = cls()
            d = item.__dict__
            d.clear()
            d["z"] = 1
            d["_error"] = problem
            d["_state"] = "failed"
            return item

        self.check(prepare)

    def test_state_first(self):
        def prepare(cls, problem):
            item = cls()
            del item.a
            item._state = "failed"
            item._error = problem
            return item

        self.check(prepare)


if __name__ == "__main__":
    unittest.main()
