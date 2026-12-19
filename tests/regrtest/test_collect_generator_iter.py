"""`list(obj)`, `tuple(obj)`, `sorted(obj)` and `set(obj)` of instances
whose `__iter__` is a generator function: the items, `__len__` and
`__length_hint__` still called where a class defines them, errors from
the generator, rebinding `__iter__`, and subclasses."""

import unittest

N = 300


class Node:
    def __init__(self, v, nxt=None):
        self.v = v
        self.nxt = nxt

    def __iter__(self):
        n = self
        while n is not None:
            yield n.v
            n = n.nxt


class WithLen:
    calls = 0

    def __init__(self, k):
        self.k = k

    def __len__(self):
        WithLen.calls += 1
        return self.k

    def __iter__(self):
        yield from range(self.k)


class WithHint:
    calls = 0

    def __length_hint__(self):
        WithHint.calls += 1
        return 2

    def __iter__(self):
        yield "a"
        yield "b"


class Raises:
    def __iter__(self):
        yield 1
        raise KeyError("boom")


class Returns:
    def __iter__(self):
        yield 1
        return 5


class Sub(Node):
    pass


class GenIterTest(unittest.TestCase):
    def test_linked_list(self):
        lst = Node(1, Node(2, Node(3)))
        for _ in range(N):
            self.assertEqual(list(lst), [1, 2, 3])
            self.assertEqual(tuple(lst), (1, 2, 3))
            self.assertEqual(sorted(Node(3, Node(1, Node(2)))), [1, 2, 3])
            self.assertEqual(set(lst), {1, 2, 3})
            self.assertEqual(list(Sub(7)), [7])

    def test_len_and_hint_called(self):
        WithLen.calls = 0
        WithHint.calls = 0
        for i in range(N):
            self.assertEqual(list(WithLen(3)), [0, 1, 2])
            self.assertEqual(list(WithHint()), ["a", "b"])
        self.assertEqual(WithLen.calls, N)
        self.assertEqual(WithHint.calls, N)

    def test_errors_and_return(self):
        for _ in range(N):
            with self.assertRaises(KeyError):
                list(Raises())
            self.assertEqual(list(Returns()), [1])

    def test_rebound_iter_and_added_len(self):
        class C:
            def __iter__(self):
                yield 1

        c = C()
        for i in range(N):
            if i == N // 3:
                def it(self):
                    yield 2
                    yield 3
                C.__iter__ = it
            if i == 2 * N // 3:
                C.__len__ = lambda self: 9
            want = [1] if i < N // 3 else [2, 3]
            self.assertEqual(list(c), want)

    def test_instance_attribute_iter_ignored(self):
        lst = Node(1)
        lst.__iter__ = lambda: iter([9])
        for _ in range(N):
            self.assertEqual(list(lst), [1])

    def test_mutation_during_iteration(self):
        lst = Node(1, Node(2))

        class Grow:
            def __iter__(self):
                for v in lst:
                    if v == 2 and lst.nxt.nxt is None:
                        lst.nxt.nxt = Node(3)
                    yield v

        self.assertEqual(list(Grow()), [1, 2, 3])


if __name__ == "__main__":
    unittest.main()
