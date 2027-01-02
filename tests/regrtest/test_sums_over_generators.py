"""What `sum()`, `all()`, `any()`, `set()`, and an empty `deque` do with a
generator's items: totals that grow past a machine word, that turn into
floats, and that are objects of the program's own, whose methods run as each
item comes.
"""

import collections
import datetime
import decimal
import gc
import unittest
import weakref
from decimal import Decimal
from fractions import Fraction

WORD = 1 << 63


def settled(f, *args):
    """`f` of the arguments, asked until its code is compiled."""
    first = f(*args)
    for _ in range(120):
        again = f(*args)
        if again != first or type(again) is not type(first):
            raise AssertionError((args, first, again))
    return first


def busy(x):
    """`x`, from a function with a handler (none that runs in line)."""
    try:
        return x
    finally:
        pass


class Money:
    def __init__(self, cents, log=None):
        self.cents = cents
        self.log = log

    def __add__(self, other):
        if isinstance(other, int):
            other = Money(other)
        if self.log is not None:
            self.log.append(("add", self.cents, other.cents))
        return Money(self.cents + other.cents, self.log or other.log)

    def __radd__(self, other):
        if self.log is not None:
            self.log.append(("radd", other, self.cents))
        return Money(other + self.cents, self.log)


class SumsOverGenerators(unittest.TestCase):
    def test_totals_past_a_word(self):
        def total(xs):
            return sum(x for x in xs)

        def of_calls(xs):
            return sum(busy(x) for x in xs)

        def from_start(xs, start):
            return sum((busy(x) for x in xs), start)

        for xs in ([WORD - 1, 1], [WORD - 1, 1, 1], [-WORD, -1],
                   [WORD - 1, 1, -1, -1], [1 << 200, 5, -(1 << 200), 7],
                   [True, WORD, True, False], [1 << 64] * 5,
                   [1 << i for i in range(0, 300, 7)],
                   [-(1 << 300), 1 << 300], []):
            want = 0
            for x in xs:
                want = want + x
            self.assertEqual(settled(total, xs), want)
            self.assertEqual(settled(of_calls, xs), want)
            self.assertEqual(sum(xs), want)
            self.assertEqual(sum(map(busy, xs)), want)
            for start in (0, 3, -(1 << 90), True):
                self.assertEqual(settled(from_start, xs, start),
                                 want + start)

    def test_the_start_and_the_items_keep_their_values(self):
        start = (1 << 100) + 1
        items = [(1 << 99) + i for i in range(20)]
        same = list(items)

        def total():
            return sum((busy(x) for x in items), start)

        want = start + 20 * (1 << 99) + 190
        for _ in range(100):
            self.assertEqual(total(), want)
        self.assertEqual(start, (1 << 100) + 1)
        self.assertEqual(items, same)

        def first():
            return sum(busy(x) for x in items[:1])

        for _ in range(100):
            got = first()
            got += 1
        self.assertEqual(items, same)

    def test_floats_among_big_ints(self):
        def total(xs, start=0):
            return sum((busy(x) for x in xs), start)

        # Past the word, the additions are `+`'s own, one rounding each.
        xs = [WORD, 1, 0.5, 1e16, 1.0, -1e16]
        want = WORD
        for x in xs[1:]:
            want = want + x
        self.assertEqual(settled(total, xs), want)
        self.assertIs(type(total(xs)), float)
        # A float's total is compensated, ints and all.
        self.assertEqual(settled(total, [1e16, 1.0, -1e16]), 1.0)
        self.assertEqual(settled(total, [1e30, 1 << 70, -1e30]),
                         float(1 << 70))
        self.assertEqual(settled(total, [0.1] * 10), 1.0)
        self.assertEqual(settled(total, [1 << 70, 2j, 1.5]),
                         (1 << 70) + 2j + 1.5)
        for _ in range(30):
            with self.assertRaises(OverflowError):
                total([0.5, 1 << 2000])
            with self.assertRaises(OverflowError):
                total([1 << 2000, 0.5])
        nan = float("nan")
        self.assertNotEqual(total([WORD, nan, 1.0]), 0.0)
        inf = float("inf")
        self.assertEqual(settled(total, [WORD, inf, 1.0]), inf)
        got = total([WORD, inf, -inf])
        self.assertNotEqual(got, got)

    def test_fractions(self):
        def harmonic(n):
            return sum(Fraction(1, i) for i in range(1, n))

        self.assertEqual(settled(harmonic, 20),
                         Fraction(275295799, 77597520))

        def mixed(n):
            return sum(Fraction(i, 2) if i % 2 else i for i in range(n))

        self.assertEqual(settled(mixed, 9), 28)
        self.assertIs(type(mixed(9)), Fraction)

    def test_decimals_and_deltas(self):
        def total(xs, start=0):
            return (sum(xs, start), sum((busy(x) for x in xs), start),
                    sum((x for x in tuple(xs)), start),
                    sum(map(busy, xs), start))

        def check(xs, want, start=0):
            for got in settled(total, xs, start):
                self.assertEqual(got, want)
                self.assertIs(type(got), type(want))

        tens = [Decimal(i) / 10 for i in range(20)]
        check(tens, Decimal("19.0"))
        self.assertEqual(str(sum(tens)), "19.0")
        check([Decimal("1.5"), 2, True, 1 << 70], Decimal("4.5") + (1 << 70))
        check([1, 2, Decimal("0.5"), 3], Decimal("6.5"))
        check([1 << 70, Decimal("0.5")], (1 << 70) + Decimal("0.5"))
        day = datetime.timedelta(1)
        check([day, day * 2, day / 2], day * 3.5, datetime.timedelta())
        when = datetime.datetime(2024, 1, 1)
        check([day, day], datetime.datetime(2024, 1, 3), when)
        check([Decimal("0.5"), Fraction(1, 2)][:1], Decimal("0.5"))
        for _ in range(40):
            for xs in ([day, day], [Decimal(1), 0.5], [0.5, Decimal(1)],
                       [Decimal(1), day], [Decimal(1), "a"],
                       [Decimal(1), Fraction(1, 2)]):
                for made in (xs, (busy(x) for x in xs)):
                    with self.assertRaises(TypeError):
                        sum(made)
        with decimal.localcontext() as ctx:
            ctx.prec = 3
            check([Decimal("1.234"), Decimal("1.234")], Decimal("2.46"))
            ctx.traps[decimal.Inexact] = True
            for _ in range(40):
                taken = []
                with self.assertRaises(decimal.Inexact):
                    sum(taken.append(x) or x
                        for x in [Decimal("1"), Decimal("1.234"), 5])
                self.assertEqual(len(taken), 2)

    def test_subclasses_of_decimal(self):
        log = []

        class Loud(Decimal):
            def __add__(self, other):
                log.append("add")
                return Loud(Decimal.__add__(self, other))

            def __radd__(self, other):
                log.append("radd")
                return Loud(Decimal.__radd__(self, other))

        for _ in range(60):
            del log[:]
            xs = [Decimal(1), Loud(2), Loud(3), Decimal(4)]
            self.assertEqual(sum(busy(x) for x in xs), 10)
            self.assertEqual(log, ["radd", "add", "add"])
            del log[:]
            self.assertEqual(sum(xs), 10)
            self.assertEqual(log, ["radd", "add", "add"])

    def test_objects_add_as_they_come(self):
        log = []

        def items(n):
            for i in range(n):
                log.append(("item", i))
                yield Money(i, log)

        want = [("item", 0), ("radd", 0, 0), ("item", 1), ("add", 0, 1),
                ("item", 2), ("add", 1, 2), ("item", 3), ("add", 3, 3)]
        for _ in range(120):
            del log[:]
            self.assertEqual(sum(items(4)).cents, 6)
            self.assertEqual(log, want)
            del log[:]
            self.assertEqual(
                sum(Money(busy(i), log) for i in range(4)).cents, 6)
            self.assertEqual(log, want[1::2])

    def test_an_addition_that_raises(self):
        class Refuses:
            def __radd__(self, other):
                raise LookupError(other)

        closed = []

        def items():
            try:
                yield 1 << 70
                yield 1
                yield Refuses()
                yield 2
            finally:
                closed.append(1)

        for _ in range(120):
            del closed[:]
            g = items()
            with self.assertRaises(LookupError) as caught:
                sum(g)
            self.assertEqual(caught.exception.args, ((1 << 70) + 1,))
            self.assertEqual(closed, [])
            self.assertEqual(next(g), 2)
            g.close()
            self.assertEqual(closed, [1])
            with self.assertRaises(TypeError):
                sum(busy(x) for x in (1 << 70, "a"))
            with self.assertRaises(AttributeError):
                sum(busy(x) for x in (Money(1), "a"))

    def test_items_die_as_they_are_added(self):
        alive = []

        class Item:
            def __radd__(self, other):
                return other + 1

        def items(n):
            for i in range(n):
                x = Item()
                alive.append(weakref.ref(x))
                yield x
                del x
                gc.collect()
                self.assertEqual(sum(r() is not None for r in alive), 0)

        for _ in range(5):
            del alive[:]
            self.assertEqual(sum(items(4)), 4)

    def test_lists(self):
        def joined(xs):
            return sum((busy(x) for x in xs), [])

        parts = [[1, 2], [], [3], [[4]], [5]]
        self.assertEqual(settled(joined, parts), [1, 2, 3, [4], 5])
        self.assertEqual(parts, [[1, 2], [], [3], [[4]], [5]])

    def test_truths_of_their_own(self):
        seen = []

        class Truth:
            def __init__(self, x):
                self.x = x

            def __bool__(self):
                seen.append(self.x)
                return self.x > 0

        class Plain:
            pass

        def every(xs):
            return all(busy(Truth(x)) for x in xs)

        def some(xs):
            return any(busy(Truth(x)) for x in xs)

        for _ in range(100):
            del seen[:]
            self.assertIs(every([1, 2, 0, 3]), False)
            self.assertEqual(seen, [1, 2, 0])
            del seen[:]
            self.assertIs(some([0, -1, 5, 6]), True)
            self.assertEqual(seen, [0, -1, 5])
            self.assertIs(every([1, 2]), True)
            self.assertIs(some([0, 0]), False)
            del seen[:]
            mixed = [1, Truth(1), 2, "a", Truth(2), Plain(), 3, Truth(0), 4]
            self.assertIs(all(busy(x) for x in mixed), False)
            self.assertEqual(seen, [1, 2, 0])
            del seen[:]
            mixed = [0, Truth(0), "", Truth(-1), (), None, Truth(1), 1]
            self.assertIs(any(busy(x) for x in mixed), True)
            self.assertEqual(seen, [0, -1, 1])

    def test_keys_of_their_own(self):
        hashed = []

        class Key:
            def __init__(self, x):
                self.x = x

            def __hash__(self):
                hashed.append(self.x)
                return hash(self.x)

            def __eq__(self, other):
                return self.x == getattr(other, "x", other)

        for _ in range(100):
            del hashed[:]
            got = set(busy(Key(x)) for x in (1, 2, 1, 3))
            self.assertEqual(hashed, [1, 2, 1, 3])
            self.assertEqual(sorted(k.x for k in got), [1, 2, 3])
            mixed = [1, Key(1), "a", Key("a"), 2, Key(3), 3]
            got = set(busy(x) for x in mixed)
            self.assertEqual(len(got), 4)
            self.assertEqual(
                sorted(str(getattr(x, "x", x)) for x in got),
                ["1", "2", "3", "a"])
            with self.assertRaises(TypeError):
                set(busy(x) for x in (Key(1), [], 1))

    def test_items_dropped(self):
        gone = []

        class Item:
            def __init__(self, x):
                self.x = x

            def __del__(self):
                gone.append(self.x)

        def items(n):
            for i in range(n):
                yield Item(i)
                gone.append("after")
                yield i

        for _ in range(60):
            del gone[:]
            d = collections.deque(items(3), maxlen=0)
            self.assertEqual(len(d), 0)
            self.assertEqual(gone, [0, "after", 1, "after", 2, "after"])


if __name__ == "__main__":
    unittest.main()
