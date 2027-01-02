"""Loops around `with` blocks, in functions whose other loops tier 2 takes.

Tier 2 never compiles a `with` block. A loop it carved out for one goes to
the frame JIT at the loop's first trigger, whether tier 2 compiled nothing
for the function or compiled its other loops. Whichever runs the loop, the
context manager's protocol must hold: `__enter__`'s result bound, `__exit__`
called once per pass with the exception (or `None`s), a true return
suppressing it, and `break`, `continue` and `return` leaving through
`__exit__`.
"""

import unittest

N = 30000


class Counter:
    def __init__(self, suppress=False):
        self.enters = 0
        self.exits = 0
        self.seen = []
        self.suppress = suppress

    def __enter__(self):
        self.enters += 1
        return self.enters

    def __exit__(self, typ, val, tb):
        self.exits += 1
        if typ is not None:
            self.seen.append(typ)
        return self.suppress


def plain(n):
    cm = Counter()
    t = 0
    for i in range(n):
        with cm as k:
            t += k - i
    return t, cm.enters, cm.exits


def after_numeric(n):
    # Tier 2 compiles the first loop; the second stays its to leave.
    t = 0
    for i in range(50000):
        t += i
    cm = Counter()
    for i in range(n):
        with cm:
            t += 1
    return t, cm.exits


def nested_numeric(n):
    cm = Counter()
    t = 0
    for j in range(n // 50):
        for i in range(50):
            t += i
        with cm:
            t += 1
    return t, cm.exits


def suppressing(n):
    cm = Counter(suppress=True)
    hit = 0
    for i in range(n):
        with cm:
            if i % 7 == 0:
                raise ValueError(i)
            hit += 1
    return hit, cm.exits, len(cm.seen)


def propagating(n):
    cm = Counter()
    caught = 0
    for i in range(n):
        try:
            with cm:
                if i % 5 == 0:
                    raise KeyError(i)
        except KeyError:
            caught += 1
    return caught, cm.exits, len(cm.seen)


def leaving(n):
    cm = Counter()
    t = 0
    for i in range(n):
        with cm:
            if i % 3 == 0:
                continue
            if i == n - 1:
                break
            t += 1
    return t, cm.enters, cm.exits


def returning(n):
    cm = Counter()
    for i in range(n):
        with cm:
            if i == n - 10:
                return i, cm.enters, cm.exits
    return None


class CompiledWithLoopTests(unittest.TestCase):
    def test_plain(self):
        self.assertEqual(plain(N), (N, N, N))

    def test_after_numeric(self):
        self.assertEqual(after_numeric(N), (sum(range(50000)) + N, N))

    def test_nested_numeric(self):
        self.assertEqual(nested_numeric(N), (sum(range(50)) * (N // 50) + N // 50, N // 50))

    def test_suppressing(self):
        raised = len(range(0, N, 7))
        self.assertEqual(suppressing(N), (N - raised, N, raised))

    def test_propagating(self):
        raised = len(range(0, N, 5))
        self.assertEqual(propagating(N), (raised, N, raised))

    def test_leaving(self):
        skipped = len(range(0, N, 3))
        last_skipped = (N - 1) % 3 == 0
        expected_t = N - skipped - (0 if last_skipped else 1)
        self.assertEqual(leaving(N), (expected_t, N, N))

    def test_returning(self):
        # The `return` inside the block runs before its own `__exit__`.
        self.assertEqual(returning(N), (N - 10, N - 9, N - 10))

    def test_repeated_calls(self):
        for _ in range(3):
            self.assertEqual(plain(N // 3), (N // 3, N // 3, N // 3))
            self.assertEqual(after_numeric(N // 3), (sum(range(50000)) + N // 3, N // 3))


if __name__ == "__main__":
    unittest.main()
