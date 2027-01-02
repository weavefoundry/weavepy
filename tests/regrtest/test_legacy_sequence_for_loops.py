"""for loops over classes iterated through __getitem__.

Compiled code builds the legacy sequence iterator for a class the
interpreter remembers as one (a Python __getitem__ and no __iter__); a
class that gains __iter__ or changes __getitem__ must be iterated as
CPython iterates it.
"""

import unittest

N = 2000


class Seq:
    def __init__(self, n):
        self.n = n

    def __len__(self):
        return self.n

    def __getitem__(self, i):
        if i >= self.n:
            raise IndexError
        return i * 2


def loop(s, n=N):
    out = []
    for _ in range(n):
        out = [x for x in s]
        total = 0
        for x in s:
            total += x
    return out, total


class LegacySequenceForLoopsTest(unittest.TestCase):
    def test_plain(self):
        self.assertEqual(loop(Seq(4)), ([0, 2, 4, 6], 12))
        self.assertEqual(loop(Seq(0)), ([], 0))

    def test_class_gains_iter(self):
        class S(Seq):
            pass

        self.assertEqual(loop(S(3)), ([0, 2, 4], 6))
        S.__iter__ = lambda self: iter([7, 8])
        self.assertEqual(loop(S(3), 5), ([7, 8], 15))
        del S.__iter__
        self.assertEqual(loop(S(3), 5), ([0, 2, 4], 6))

    def test_getitem_replaced(self):
        class S(Seq):
            pass

        self.assertEqual(loop(S(2)), ([0, 2], 2))

        def other(self, i):
            if i >= 3:
                raise IndexError
            return -i

        S.__getitem__ = other
        self.assertEqual(loop(S(2), 5), ([0, -1, -2], -3))

    def test_iter_type_and_errors(self):
        s = Seq(2)
        it = iter(s)
        self.assertEqual(type(it).__name__, type(iter(Seq(1))).__name__)
        self.assertEqual(list(it), [0, 2])

        class Bad(Seq):
            def __getitem__(self, i):
                if i == 1:
                    raise KeyError(i)
                return i

        for _ in range(3):
            with self.assertRaises(KeyError):
                for x in Bad(3):
                    pass

    def test_subclass_of_builtin(self):
        class L(list):
            __iter__ = None

        with self.assertRaises(TypeError):
            for x in L([1, 2]):
                pass


if __name__ == "__main__":
    unittest.main()
