"""`deque(xs, maxlen=n)` and other keyword constructions.

The exact class builds natively when its keywords name the next positional
parameters in order; every other spelling, bad value or changed class must
behave as `__init__` has it.
"""

import unittest
from collections import deque


class KeywordConstructionTests(unittest.TestCase):
    def test_maxlen_keyword(self):
        src = list(range(20))
        for i in range(300):
            d = deque(src, maxlen=5)
            d.appendleft(i)
            self.assertEqual(list(d), [i, 15, 16, 17, 18])
            self.assertEqual(d.maxlen, 5)
        self.assertEqual(list(deque((1, 2, 3), maxlen=None)), [1, 2, 3])
        self.assertEqual(deque([1, 2, 3], maxlen=None).maxlen, None)
        self.assertEqual(list(deque([1, 2, 3], maxlen=0)), [])
        self.assertEqual(list(deque(iterable=[1, 2], maxlen=1)), [2])
        self.assertEqual(list(deque(iterable="ab")), ["a", "b"])
        self.assertEqual(deque(maxlen=3).maxlen, 3)
        self.assertEqual(list(deque(iter([1, 2, 3]), maxlen=2)), [2, 3])
        self.assertEqual(list(deque(range(5), maxlen=2)), [3, 4])

    def test_consume_idiom(self):
        it = iter(range(10))
        deque(it, maxlen=0)
        self.assertEqual(list(it), [])

    def test_independent_copy(self):
        src = [1, 2, 3]
        d = deque(src, maxlen=2)
        src.append(4)
        d.append(5)
        self.assertEqual(src, [1, 2, 3, 4])
        self.assertEqual(list(d), [3, 5])

    def test_errors(self):
        with self.assertRaises(ValueError):
            deque([1], maxlen=-1)
        with self.assertRaises(TypeError):
            deque([1], maxlen=1.5)
        with self.assertRaises(TypeError):
            deque([1], maxlen="2")
        with self.assertRaises(TypeError):
            deque([1], size=2)
        with self.assertRaises(TypeError):
            deque([1], 2, maxlen=2)
        with self.assertRaises(TypeError):
            deque(maxlen=2, iterable=[1], extra=3)

    def test_subclass_and_changed_init(self):
        class D(deque):
            def __init__(self, iterable=(), maxlen=None):
                super().__init__(iterable, maxlen)
                self.tag = maxlen

        d = D([1, 2, 3], maxlen=2)
        self.assertIs(type(d), D)
        self.assertEqual((list(d), d.tag), ([2, 3], 2))
        for _ in range(100):
            self.assertEqual(list(D("abc", maxlen=1)), ["c"])
            self.assertEqual(list(deque("abc", maxlen=1)), ["c"])

    def test_keywords_out_of_order(self):
        # (They bind as `__init__` binds them.)
        self.assertEqual(list(deque(maxlen=2, iterable=[1, 2, 3])), [2, 3])


if __name__ == "__main__":
    unittest.main()
