"""Classes that are sequences by `__getitem__` alone, handed to builtins.

`iter(seq)` of a class with `__getitem__` and no `__iter__` asks
`seq[0]`, `seq[1]`, ... until an `IndexError`. `list`, `tuple`, `zip`,
`enumerate`, `sum`, `sorted`, `in`, unpacking and `reversed` all step
that iterator, and a body such as `return self.items[i]` is read with no
call at all. These tests pin what each consumer gets, how the iteration
ends, what the iterator keeps afterwards, and what a tracer still sees.
"""

import operator
import sys
import unittest

ROUNDS = 300


class Wraps:
    def __init__(self, xs):
        self.xs = xs

    def __len__(self):
        return len(self.xs)

    def __getitem__(self, i):
        return self.xs[i]


class Computed:
    def __init__(self, n):
        self.n = n

    def __len__(self):
        return self.n

    def __getitem__(self, i):
        if i >= self.n:
            raise IndexError(i)
        return i * i


class Bare:
    def __getitem__(self, i):
        if i >= 4:
            raise IndexError
        return i


class Stops:
    def __getitem__(self, i):
        if i >= 3:
            raise StopIteration
        return i


class Fails:
    def __len__(self):
        return 5

    def __getitem__(self, i):
        if i == 2:
            raise ValueError("two")
        if i >= 5:
            raise IndexError
        return i


class Keyed:
    def __init__(self):
        self.d = {0: "a", 1: "b"}

    def __len__(self):
        return 3

    def __getitem__(self, i):
        return self.d[i]


class Text:
    def __init__(self):
        self.s = "héllo"

    def __len__(self):
        return 5

    def __getitem__(self, i):
        return self.s[i]


class Shifted:
    def __init__(self):
        self.xs = [1, 2, 3]

    def __len__(self):
        return 3

    def __getitem__(self, i):
        return self.xs[i - 3]


def outcome(f):
    try:
        return f()
    except Exception as e:
        return type(e).__name__, str(e)


class Consumers(unittest.TestCase):
    def check(self, make, want):
        for _ in range(ROUNDS):
            q = make()
            self.assertEqual(list(q), want)
            self.assertEqual(tuple(q), tuple(want))
            self.assertEqual([v for v in q], want)
            self.assertEqual(list(zip(q, q)), list(zip(want, want)))
            self.assertEqual(list(enumerate(q)), list(enumerate(want)))
            self.assertEqual(list(map(str, q)), [str(v) for v in want])
            self.assertEqual(sorted(q, key=repr), sorted(want, key=repr))
            self.assertEqual([*q, *q], want + want)
            self.assertEqual(set(q), set(want))
            self.assertEqual(dict.fromkeys(q), dict.fromkeys(want))
            self.assertEqual((want[0] in q) if want else None, True if want else None)
            self.assertFalse(object() in q)

    def test_a_wrapped_list(self):
        for n in (0, 1, 2, 7, 40):
            xs = list(range(n))
            self.check(lambda: Wraps(xs), xs)

    def test_a_wrapped_tuple_and_string(self):
        self.check(lambda: Wraps(("a", "b", "c")), ["a", "b", "c"])
        self.check(Text, ["h", "é", "l", "l", "o"])

    def test_a_computed_item(self):
        for n in (0, 1, 5):
            self.check(lambda: Computed(n), [i * i for i in range(n)])

    def test_an_index_the_body_shifts(self):
        # Indexes -3 to 2 all answer: the walk ends at the seventh read.
        self.check(Shifted, [1, 2, 3, 1, 2, 3])

    def test_reversed(self):
        for _ in range(ROUNDS):
            for n in (0, 1, 2, 7):
                xs = list(range(n))
                self.assertEqual(list(reversed(Wraps(xs))), xs[::-1])
                self.assertEqual(
                    list(reversed(Computed(n))), [i * i for i in range(n)][::-1]
                )
                self.assertEqual(
                    list(zip(reversed(Wraps(xs)), Wraps(xs))), list(zip(xs[::-1], xs))
                )
            self.assertEqual(sum(reversed(Computed(5))), 30)


class Ends(unittest.TestCase):
    def test_a_bare_raise_ends_quietly(self):
        for _ in range(ROUNDS):
            self.assertEqual(list(Bare()), [0, 1, 2, 3])
            self.assertEqual([v for v in Bare()], [0, 1, 2, 3])
            self.assertEqual(list(zip(Bare(), range(10))), [(i, i) for i in range(4)])
            self.assertEqual(list(Stops()), [0, 1, 2])
            self.assertEqual([v for v in Stops()], [0, 1, 2])

    def test_any_other_error_passes_through(self):
        for _ in range(ROUNDS):
            for f in (
                lambda: list(Fails()),
                lambda: [v for v in Fails()],
                lambda: list(zip(Fails(), range(10))),
                lambda: list(reversed(Fails())),
                lambda: sum(Fails()),
            ):
                self.assertEqual(outcome(f), ("ValueError", "two"))
            self.assertEqual(outcome(lambda: list(Keyed())), ("KeyError", "2"))
            self.assertEqual(outcome(lambda: [v for v in Keyed()]), ("KeyError", "2"))
            self.assertEqual(
                outcome(lambda: list(reversed(Keyed()))), ("KeyError", "2")
            )

    def test_next_at_the_end(self):
        for _ in range(ROUNDS):
            it = iter(Wraps([1]))
            self.assertEqual((next(it), next(it, "d"), next(it, "d")), (1, "d", "d"))
            with self.assertRaises(StopIteration) as caught:
                next(it)
            self.assertEqual(caught.exception.args, ())


class IteratorState(unittest.TestCase):
    def test_exhaustion_sticks(self):
        for _ in range(ROUNDS):
            s = Wraps([1, 2, 3])
            it = iter(s)
            got = [next(it), operator.length_hint(it)]
            s.xs.append(4)
            got += list(it)
            s.xs.append(5)
            got += list(it)
            self.assertEqual(got, [1, 2, 2, 3, 4])
            r = reversed(s)
            got = [next(r), operator.length_hint(r)]
            del s.xs[2:]
            self.assertEqual(got + list(r) + list(r), [5, 4])

    def test_setstate_clamps(self):
        for _ in range(ROUNDS):
            it = iter(Wraps([10, 20, 30, 40]))
            next(it)
            it.__setstate__(-5)
            self.assertEqual(list(it), [10, 20, 30, 40])
            r = reversed(Wraps([1, 2, 3, 4]))
            r.__setstate__(1)
            self.assertEqual(list(r), [2, 1])
            # Past the end, the index is the last item's.
            r = reversed(Wraps([1, 2]))
            r.__setstate__(7)
            self.assertEqual(list(r), [2, 1])
            r = reversed(Wraps([1, 2]))
            r.__setstate__(-9)
            self.assertEqual(list(r), [])
            # An exhausted iterator ignores the state.
            r = reversed(Wraps([1]))
            self.assertEqual(list(r), [1])
            r.__setstate__(0)
            self.assertEqual(list(r), [])

    def test_a_getitem_that_steps_its_own_iterator(self):
        class Reenters:
            def __init__(self):
                self.it = None
                self.xs = list(range(8))

            def __getitem__(self, i):
                if i == 2 and self.it is not None:
                    it, self.it = self.it, None
                    return ("re", next(it))
                return self.xs[i]

        for _ in range(ROUNDS):
            r = Reenters()
            r.it = it = iter(r)
            self.assertEqual(list(it), [0, 1, ("re", 2), 4, 5, 6, 7])

    def test_the_sequence_is_released_at_the_end(self):
        log = []

        class Logged:
            def __init__(self):
                self.xs = [1, 2]

            def __getitem__(self, i):
                return self.xs[i]

            def __del__(self):
                log.append("del")

        for _ in range(ROUNDS):
            del log[:]
            it = iter(Logged())
            self.assertEqual(list(it), [1, 2])
            log.append("after")
            self.assertEqual(log, ["del", "after"])


class ClassChanges(unittest.TestCase):
    def test_a_class_that_gains_and_loses_iter(self):
        class Base:
            def __init__(self):
                self.xs = [1, 2, 3]

            def __getitem__(self, i):
                return self.xs[i]

        class Derived(Base):
            pass

        for _ in range(ROUNDS):
            self.assertEqual([list(Base()), list(Derived())], [[1, 2, 3], [1, 2, 3]])
            Base.__iter__ = lambda self: iter("ab")
            self.assertEqual([list(Base()), list(Derived())], [["a", "b"], ["a", "b"]])
            del Base.__iter__
            self.assertEqual([list(Base()), list(Derived())], [[1, 2, 3], [1, 2, 3]])
            Derived.__iter__ = None
            with self.assertRaises(TypeError):
                list(Derived())
            del Derived.__iter__
            # An instance attribute is not the class's slot.
            b = Base()
            b.__iter__ = lambda: iter("zz")
            self.assertEqual(list(b), [1, 2, 3])

    def test_a_getitem_swapped_between_steps(self):
        class Swapped:
            def __init__(self):
                self.xs = [1, 2, 3, 4, 5, 6]

            def __getitem__(self, i):
                return self.xs[i]

        plain = Swapped.__getitem__
        for _ in range(ROUNDS):
            it = iter(Swapped())
            got = [next(it), next(it)]
            Swapped.__getitem__ = lambda self, i: -self.xs[i]
            got.append(next(it))
            Swapped.__getitem__ = plain
            self.assertEqual(got + list(it), [1, 2, -3, 4, 5, 6])


class Tracing(unittest.TestCase):
    def test_a_tracer_sees_every_getitem_call(self):
        def run():
            s = Wraps([1, 2, 3])
            return [list(s), [v for v in s], list(reversed(s)), list(zip(s, s))]

        for _ in range(ROUNDS):
            want = run()
        calls = []

        def tracer(frame, event, arg):
            if event == "call":
                calls.append(frame.f_code.co_name)

        sys.settrace(tracer)
        try:
            got = run()
        finally:
            sys.settrace(None)
        self.assertEqual(got, want)
        # Four reads for each forward pass but `zip`'s second (which is
        # never asked past the first's end), three for `reversed`.
        self.assertEqual(calls.count("__getitem__"), 18)
        self.assertEqual(
            set(calls) - {"run", "__init__", "__getitem__", "__len__", "<listcomp>"},
            set(),
        )


if __name__ == "__main__":
    unittest.main()
