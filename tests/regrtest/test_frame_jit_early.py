"""Code the frame JIT compiles early, while its worker is idle, computes
what it computes interpreted: loop-free functions called a few hundred
times, generator steps, constructors a native caller runs, and functions
whose rarely taken branches first run after the compile."""
import os
import subprocess
import sys
import textwrap
import unittest

BODY = textwrap.dedent('''
    import sys

    class Point:
        __slots__ = ("x", "y")

        def __init__(self, x, y=0):
            self.x = x
            self.y = y

        def norm1(self):
            return abs(self.x) + abs(self.y)

        @property
        def swapped(self):
            return Point(self.y, self.x)

    class Account:
        def __init__(self, owner, balance=0):
            self.owner = owner
            self.balance = balance
            self.log = []

        def deposit(self, amount):
            if amount <= 0:
                raise ValueError("amount must be positive: %r" % (amount,))
            self.balance += amount
            self.log.append(amount)
            return self.balance

    def classify(v, *, low=10, high=100):
        if v < low:
            return "low"
        if v < high:
            return "mid"
        if v == 4242:
            return "rare"
        return "high"

    def fib(k):
        return k if k < 2 else fib(k - 1) + fib(k - 2)

    def make_adder(k):
        def add(v, scale=1):
            return (v + k) * scale
        return add

    def pairs(n):
        for i in range(n):
            yield i, i * i

    def describe(obj):
        if isinstance(obj, Point):
            return "P(%d,%d)" % (obj.x, obj.y)
        if isinstance(obj, str):
            return obj.upper()
        if obj is None:
            return "none"
        return repr(obj)

    def main(n):
        out = []
        acc = 0
        add3 = make_adder(3)
        kinds = {}
        for i in range(n):
            p = Point(i, -i)
            acc += p.norm1() + p.swapped.x
            k = classify(i if i != n - 1 else 4242)
            kinds[k] = kinds.get(k, 0) + 1
            acc += add3(i, scale=2) + add3(i)
            acc += len(describe(p)) + len(describe("ab")) + len(describe(None))
        out.append(acc)
        out.append(sorted(kinds.items()))
        out.append(fib(18))
        out.append(sum(a + b for a, b in pairs(n)))
        acct = Account("ann")
        failed = 0
        for i in range(n):
            try:
                acct.deposit(i % 7 - 1 if i > n - 20 else 5)
            except ValueError as e:
                failed += 1
                last = str(e)
        out.append((acct.balance, len(acct.log), failed, last))
        objs = [Point(1, 2), "x", None, 3.5, [1], Point(3, 4)]
        out.append([describe(o) for o in objs for _ in range(n // 200 + 1)][-6:])
        return out

    print(main(int(sys.argv[1])))
''')


def run(n, **env):
    full = dict(os.environ)
    full.pop("WEAVEPY_FRAME_JIT_SYNC", None)
    full.update(env)
    r = subprocess.run(
        [sys.executable, "-c", BODY, str(n)],
        capture_output=True,
        text=True,
        env=full,
        timeout=120,
    )
    if r.returncode != 0:
        raise AssertionError(r.stderr[-2000:])
    return r.stdout


class EarlyCompileTests(unittest.TestCase):
    def test_same_results_at_every_setting(self):
        for n in (40, 700, 6000):
            want = run(n, WEAVEPY_FRAME_JIT_EARLY="0")
            for early in ("1", "5", "50"):
                with self.subTest(n=n, early=early):
                    self.assertEqual(run(n, WEAVEPY_FRAME_JIT_EARLY=early), want)
            with self.subTest(n=n, early="default"):
                self.assertEqual(run(n), want)

    def test_known_values(self):
        out = run(700)
        self.assertIn("2584", out)
        self.assertIn("('rare', 1)", out)
        self.assertIn("amount must be positive", out)


if __name__ == "__main__":
    unittest.main()
