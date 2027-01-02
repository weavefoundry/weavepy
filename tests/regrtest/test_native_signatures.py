"""The signatures of functions that aren't written in Python."""

import bisect
import collections
import datetime
import functools
import heapq
import inspect
import json
import math
import operator
import random
import re
import sys
import time
import unittest


class Signatures(unittest.TestCase):
    def check(self, function, wanted):
        self.assertEqual(str(inspect.signature(function)), wanted)

    def test_functions(self):
        for function, wanted in [
            (math.sqrt, "(x, /)"),
            (math.isclose, "(a, b, *, rel_tol=1e-09, abs_tol=0.0)"),
            (time.time, None),
            (heapq.heappush, "(heap, item, /)"),
            (bisect.bisect_left, "(a, x, lo=0, hi=None, *, key=None)"),
            (operator.index, "(a, /)"),
            (sys.intern, "(string, /)"),
            (sorted, "(iterable, /, *, key=None, reverse=False)"),
            (len, "(obj, /)"),
        ]:
            with self.subTest(function):
                if wanted is None:
                    self.assertNotIn("tzinfo", str(function.__text_signature__))
                else:
                    self.check(function, wanted)

    def test_methods(self):
        for function, wanted in [
            (str.split, "(self, /, sep=None, maxsplit=-1)"),
            ("".split, "(sep=None, maxsplit=-1)"),
            (list.sort, "(self, /, *, key=None, reverse=False)"),
            ([].append, "(object, /)"),
            (dict.get, "(self, key, default=None, /)"),
            (collections.OrderedDict.move_to_end, "(self, /, key, last=True)"),
            (random.random, "()"),
            (random.getrandbits, "(k, /)"),
            (datetime.datetime.isoformat, None),
        ]:
            with self.subTest(function):
                if wanted is not None:
                    self.check(function, wanted)

    def test_written_in_python(self):
        # (The parameters' names; one that is native may take `self` by
        # position only.)
        for function, wanted in [
            (random.randint, ["a", "b"]),
            (random.choices, ["population", "weights", "cum_weights", "k"]),
            (functools.partialmethod.__get__, ["self", "obj", "cls"]),
            (re.sub, ["pattern", "repl", "string", "count", "flags"]),
            (json.JSONEncoder.default, ["self", "o"]),
        ]:
            with self.subTest(function):
                names = list(inspect.signature(function).parameters)
                self.assertEqual([n for n in names if n != "args"], wanted)

    def test_binding(self):
        bound = inspect.signature("".split).bind(",", maxsplit=2)
        self.assertEqual(bound.arguments, {"sep": ",", "maxsplit": 2})
        with self.assertRaises(TypeError):
            inspect.signature(math.sqrt).bind(1, 2)

    def test_without_one(self):
        for function in max, dict.update:
            with self.subTest(function), self.assertRaises(ValueError):
                inspect.signature(function)


if __name__ == "__main__":
    unittest.main()
