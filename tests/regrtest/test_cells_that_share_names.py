"""A cell variable can share its name with a comprehension's variable.

The comprehension is compiled in place, so that its variable is a plain
local of the function, next to the cell of the same name.
"""

import sys
import unittest
from contextlib import contextmanager


class Model:
    pass


def dirty(a, b, c, d, e, f, g):
    # Leaves its arguments where the next call's locals will lie.
    z = y = x = w = v = a
    return z is y is x is w is v


def loop(parser, models, *, early, copies=None):
    written = {} if copies is None else {
        id(model): ctx for ctx in copies for model in ctx}
    for model in models:
        if parser(model, early) is None:
            continue
        yield_later = (field for field in written if model is not None)
        del yield_later


def unset(flag, xs=()):
    def get():
        return name
    if flag:
        return [name for name in xs]
    try:
        return get()
    except NameError:
        return "unset"
    name = 1


@contextmanager
def scope():
    yield


def in_scope(parser, models, *, early=False, copies=None):
    with scope():
        loop(parser, models, early=early, copies=copies)


class Step:
    def __init__(self, run):
        self.run = run


class Runner:
    def run_step(self, step, parser, models):
        step.run(parser, models)


STEPS = [Step(lambda p, m: in_scope(p, m, early=True)),
         Step(lambda p, m: in_scope(p, m))]


def outer(parser, models):
    for model in models:
        id(model)
    names = {model.name for model in models}
    for step in STEPS:
        Runner().run_step(step, parser, models)
    return len(names)


def nothing(model, early):
    return None


class CellsThatShareNames(unittest.TestCase):
    def check(self, function, rounds=6000):
        models = [Model(), Model()]
        for i, model in enumerate(models):
            model.name = i
        before = [sys.getrefcount(m) for m in models]
        for _ in range(rounds):
            dirty(*models, *models, *models, models[0])
            function(models)
        self.assertEqual([sys.getrefcount(m) for m in models], before)

    def test_counts_through_steps(self):
        self.check(lambda models: outer(nothing, models))

    def test_counts_in_a_scope(self):
        self.check(lambda models: in_scope(nothing, models))

    def test_counts_of_a_plain_call(self):
        self.check(lambda models: loop(nothing, models, early=True))

    def test_no_models(self):
        for _ in range(6000):
            outer(nothing, [])

    def test_a_cell_starts_unset(self):
        def both(models):
            dirty(*models, *models, *models, models[0])
            self.assertEqual(unset(False), "unset")
            self.assertEqual(unset(True, models), models)
        self.check(both)

    def test_an_argument_is_its_cell(self):
        def f(xs, x, *args, **kwargs):
            a = [x for x in xs]
            b = [args for args in xs]
            c = [kwargs for kwargs in xs]
            return a, b, c, (lambda: (x, args, kwargs))()
        for _ in range(3000):
            self.assertEqual(
                f([1, 2], 7, 8, k=9),
                ([1, 2], [1, 2], [1, 2], (7, (8,), {"k": 9})))

    def test_frame_locals(self):
        def f(xs):
            get = lambda: x
            seen = [sys._getframe().f_locals.get("x") for x in xs]
            x = 5
            return seen, get(), sys._getframe().f_locals["x"]
        for _ in range(300):
            self.assertEqual(f([1, 2]), ([1, 2], 5, 5))


if __name__ == "__main__":
    unittest.main()
