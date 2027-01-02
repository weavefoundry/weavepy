"""range() of bounds with __index__: values, call counts and order, errors."""

import unittest

N = 300


class Idx:
    def __init__(self, n):
        self.n = n

    def __index__(self):
        return self.n


class Counted:
    calls = []

    def __init__(self, n):
        self.n = n

    def __index__(self):
        Counted.calls.append(self.n)
        return self.n


class Bad:
    def __index__(self):
        return "x"


class Big:
    def __index__(self):
        return 2**70


class MyInt(int):
    def __index__(self):
        raise AssertionError("an int subclass is used as it is")


class RangeIndexTest(unittest.TestCase):
    def test_values(self):
        a, b, c = Idx(2), Idx(9), Idx(3)
        for i in range(N):
            self.assertEqual(range(a), range(2))
            self.assertEqual(list(range(b)), list(range(9)))
            self.assertEqual(range(a, b), range(2, 9))
            self.assertEqual(range(1, b), range(1, 9))
            self.assertEqual(range(a, 5), range(2, 5))
            self.assertEqual(range(a, b, c), range(2, 9, 3))
            self.assertEqual(len(range(Idx(i))), i)
            self.assertEqual(range(Idx(-i)), range(-i))

    def test_called_once_in_order(self):
        for _ in range(N):
            Counted.calls.clear()
            range(Counted(1), Counted(5), Counted(2))
            self.assertEqual(Counted.calls, [1, 5, 2])
            Counted.calls.clear()
            range(Counted(4))
            self.assertEqual(Counted.calls, [4])

    def test_errors(self):
        for _ in range(50):
            with self.assertRaises(TypeError):
                range(Bad())
            with self.assertRaises(TypeError):
                range(Idx(1), Bad())
            with self.assertRaises(ValueError):
                range(Idx(1), Idx(5), Idx(0))
            Counted.calls.clear()
            with self.assertRaises(TypeError):
                range(1.5, Counted(3))
            self.assertEqual(Counted.calls, [])
            Counted.calls.clear()
            with self.assertRaises(TypeError):
                range(Counted(3), 1.5)
            self.assertEqual(Counted.calls, [3])
            with self.assertRaises(TypeError):
                range(Idx(1), Idx(2), Idx(3), Idx(4))

    def test_big_and_subclass(self):
        for _ in range(50):
            r = range(Big())
            self.assertEqual(r.stop, 2**70)
            self.assertEqual(range(Idx(1), Big())[-1], 2**70 - 1)
            self.assertEqual(range(MyInt(4)), range(4))
            self.assertEqual(range(True, Idx(3)), range(1, 3))
            self.assertIs(type(range(Idx(3)).stop), int)


if __name__ == "__main__":
    unittest.main()
