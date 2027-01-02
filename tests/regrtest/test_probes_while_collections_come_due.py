"""An attribute probe answers the same whatever comes due while its hook runs.

`hasattr` and `getattr` with a default take the `AttributeError` of a class's
`__getattr__`, also of one that keeps the error, and also when a garbage
collection comes due at that moment.
"""

import gc
import unittest


class Keeps:
    last = None

    def __getattr__(self, name):
        e = AttributeError(name)
        self.__dict__["last"] = e
        raise e


class KeepsSub:
    class Missing(AttributeError):
        pass

    def __init__(self):
        self.errors = []

    def __getattr__(self, name):
        e = self.Missing(name)
        self.errors.append(e)
        if len(self.errors) > 5:
            self.errors.clear()
        raise e


class KeepsOther:
    def __init__(self):
        self.last = None

    def __getattr__(self, name):
        self.last = ValueError(name)
        raise self.last


def with_default(x, n):
    for _ in range(n):
        e = x.__dict__
        if getattr(x, "missing", None) is not None:
            return False
    return e is x.__dict__


def truth(x, n):
    for _ in range(n):
        if hasattr(x, "missing"):
            return False
    return True


def after_reading(x, n):
    for _ in range(n):
        hasattr(x, "missing")
        e = x.last
        if getattr(x, "other", 3) != 3:
            return False
        if e is x.last:
            return False
    return True


def caught(x, n):
    for _ in range(n):
        try:
            x.missing
        except AttributeError as e:
            if e.args != ("missing",):
                return False
        else:
            return False
    return True


def passed_on(x, n):
    for _ in range(n):
        try:
            getattr(x, "missing", None)
        except ValueError as e:
            if e is not x.last:
                return False
        else:
            return False
    return True


class Probes(unittest.TestCase):
    def setUp(self):
        self.addCleanup(gc.set_threshold, *gc.get_threshold())

    def sweep(self, probe, make):
        for threshold in range(40, 900, 13):
            gc.set_threshold(threshold)
            self.assertTrue(probe(make(), 120), threshold)

    def test_with_default(self):
        self.sweep(with_default, Keeps)
        self.sweep(with_default, KeepsSub)

    def test_truth(self):
        self.sweep(truth, Keeps)
        self.sweep(truth, KeepsSub)

    def test_after_reading(self):
        self.sweep(after_reading, Keeps)

    def test_caught(self):
        self.sweep(caught, Keeps)
        self.sweep(caught, KeepsSub)

    def test_other_errors_pass(self):
        self.sweep(passed_on, KeepsOther)


if __name__ == "__main__":
    unittest.main()
