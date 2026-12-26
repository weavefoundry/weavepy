"""`len(dq)` in a hot loop reads a deque's length by its direct
operation; deques with a `maxlen`, subclasses with and without their own
`__len__`, a class that borrows `deque.__len__` for another receiver, and
a deque's `__len__` replaced on a subclass later match the general
`len()`."""

import collections
import unittest


class Plain(collections.deque):
    pass


class Counted(collections.deque):
    def __len__(self):
        return 7


class Borrow:
    __len__ = collections.deque.__len__


class DequeLenLoops(unittest.TestCase):
    def test_lengths(self):
        dq = collections.deque()
        bounded = collections.deque(maxlen=5)
        sub = Plain()
        seen = []
        for i in range(20000):
            dq.append(i)
            bounded.append(i)
            sub.appendleft(i)
            if len(dq) > 10:
                dq.popleft()
            if len(sub) > 3:
                sub.pop()
            if i < 12:
                seen.append((len(dq), len(bounded), len(sub)))
        self.assertEqual(seen[0], (1, 1, 1))
        self.assertEqual(seen[11], (10, 5, 3))
        self.assertEqual((len(dq), len(bounded), len(sub)), (10, 5, 3))

    def test_overrides(self):
        c = Counted([1, 2])
        n = 0
        for i in range(5000):
            n += len(c)
        self.assertEqual(n, 35000)
        b = Borrow()
        for i in range(500):
            with self.assertRaises(TypeError):
                len(b)

    def test_replaced_later(self):
        class D(collections.deque):
            pass

        d = D([1, 2, 3])
        out = []
        for i in range(3000):
            out.append(len(d))
        D.__len__ = lambda self: 99
        for i in range(3000):
            out.append(len(d))
        self.assertEqual((out.count(3), out.count(99)), (3000, 3000))


if __name__ == "__main__":
    unittest.main()
