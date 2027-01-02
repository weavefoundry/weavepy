"""list() and iter() over Python iterator classes whose answers change.

The checks for __len__, __length_hint__ and an __iter__ result's
__next__ are remembered per class version.
"""

import unittest

N = 2000


class It:
    def __init__(self, n=3):
        self.i = 0
        self.n = n

    def __iter__(self):
        return self

    def __next__(self):
        self.i += 1
        if self.i > self.n:
            raise StopIteration
        return self.i


class LateNext:
    def __iter__(self):
        return self


class Holder:
    def __init__(self, it):
        self.it = it

    def __iter__(self):
        return self.it


class IteratorClassChecksTest(unittest.TestCase):
    def test_plain(self):
        for _ in range(N):
            r = list(It())
        self.assertEqual(r, [1, 2, 3])
        self.assertEqual(list(It(0)), [])

    def test_length_hint_added(self):
        class H(It):
            pass

        for _ in range(N):
            self.assertEqual(list(H()), [1, 2, 3])
        calls = []
        H.__length_hint__ = lambda self: calls.append(1) or 3
        self.assertEqual(list(H()), [1, 2, 3])
        self.assertEqual(calls, [1])
        del H.__length_hint__
        self.assertEqual(list(H()), [1, 2, 3])

    def test_len_added(self):
        class L(It):
            pass

        for _ in range(N):
            self.assertEqual(list(L()), [1, 2, 3])
        L.__len__ = lambda self: -1
        with self.assertRaises(ValueError):
            list(L())
        del L.__len__
        self.assertEqual(list(L()), [1, 2, 3])

    def test_non_iterator_result(self):
        for _ in range(3):
            with self.assertRaisesRegex(TypeError, "non-iterator"):
                iter(LateNext())
        with self.assertRaisesRegex(TypeError, "non-iterator"):
            iter(Holder(LateNext()))
        with self.assertRaisesRegex(TypeError, "non-iterator"):
            list(Holder([1]))

        class Late(LateNext):
            pass

        with self.assertRaises(TypeError):
            iter(Late())
        Late.__next__ = lambda self: 1
        it = iter(Late())
        self.assertEqual(next(it), 1)
        self.assertIs(iter(Holder(it)), it)
        del Late.__next__
        with self.assertRaises(TypeError):
            iter(Late())

    def test_length_probe_errors(self):
        class A:
            def __iter__(self):
                return iter([1])

            def __len__(self):
                return -1

        class B(A):
            def __len__(self):
                return "x"

        class C:
            def __iter__(self):
                return iter([1])

            def __length_hint__(self):
                return -2

        class D(C):
            def __length_hint__(self):
                return "x"

        class E(C):
            def __length_hint__(self):
                return NotImplemented

        class F(A):
            def __len__(self):
                return 2 ** 70

        with self.assertRaisesRegex(ValueError, "should return >= 0"):
            list(A())
        self.assertEqual(list(B()), [1])
        with self.assertRaisesRegex(ValueError, "should return >= 0"):
            list(C())
        with self.assertRaisesRegex(TypeError, "must be an integer"):
            list(D())
        self.assertEqual(list(E()), [1])
        with self.assertRaises(OverflowError):
            list(F())

    def test_instance_next_not_enough(self):
        x = LateNext()
        x.__next__ = lambda: 1
        with self.assertRaises(TypeError):
            iter(x)


if __name__ == "__main__":
    unittest.main()
