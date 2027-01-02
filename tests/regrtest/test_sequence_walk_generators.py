"""`collections.abc.Sequence` iteration, and subscripts that only delegate.

`Sequence.__iter__` is a generator that walks `self[0]`, `self[1]`, ...
until an `IndexError`. A step of that walk whose `__getitem__` answers
with no code to run is taken on the suspended frame, and `obj[key]` of a
class whose `__getitem__` is `return self.items[key]` reads the item with
no call. These tests pin that the generator is still a generator (its
frame, `send`, `throw`, `close`), that the walk sees every change made
between steps, and what each delegating subscript answers.
"""

import inspect
import itertools
import unittest
from collections import UserList
from collections.abc import Sequence

ROUNDS = 300


class Wraps(Sequence):
    def __init__(self, xs):
        self.xs = xs

    def __len__(self):
        return len(self.xs)

    def __getitem__(self, i):
        return self.xs[i]


class Computed(Sequence):
    def __init__(self, n):
        self.n = n

    def __len__(self):
        return self.n

    def __getitem__(self, i):
        if i >= self.n or i < -self.n:
            raise IndexError(i)
        return i * i


class Fails(Sequence):
    def __len__(self):
        return 6

    def __getitem__(self, i):
        if i == 3:
            raise ValueError("three")
        if i >= 6:
            raise IndexError
        return i


class LenLies(Sequence):
    def __init__(self):
        self.xs = [1, 2, 3]

    def __len__(self):
        return 10

    def __getitem__(self, i):
        return self.xs[i]


class Plain:
    def __init__(self, xs):
        self.xs = xs

    def __getitem__(self, i):
        return self.xs[i]


WALK = """
def walk(self):
    i = 0
    try:
        while True:
            v = self[i]
            yield v
            i += 1
    except IndexError:
        return
"""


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
            self.assertEqual([v for v in q], want)
            self.assertEqual(tuple(iter(q)), tuple(want))
            self.assertEqual(list(reversed(q)), want[::-1])
            self.assertEqual(list(zip(q, q)), list(zip(want, want)))
            self.assertEqual(list(enumerate(q)), list(enumerate(want)))
            self.assertEqual(sum(1 for _ in q), len(want))
            self.assertEqual(sorted(q, key=repr), sorted(want, key=repr))
            self.assertEqual(None in q, None in want)
            if want:
                self.assertTrue(want[-1] in q)
                self.assertEqual(q.index(want[-1]), want.index(want[-1]))
                self.assertEqual(q.count(want[0]), want.count(want[0]))

    def test_a_wrapped_list_and_tuple(self):
        for n in (0, 1, 2, 7, 40):
            xs = list(range(n))
            self.check(lambda: Wraps(xs), xs)
        self.check(lambda: Wraps(tuple("abcde")), list("abcde"))

    def test_a_computed_item(self):
        for n in (0, 1, 7):
            self.check(lambda: Computed(n), [i * i for i in range(n)])

    def test_a_user_list(self):
        for n in (0, 1, 7, 40):
            self.check(lambda: UserList(range(n)), list(range(n)))

    def test_errors_and_a_length_that_lies(self):
        for _ in range(ROUNDS):
            self.assertEqual(outcome(lambda: list(Fails())), ("ValueError", "three"))
            self.assertEqual(
                outcome(lambda: [v for v in Fails()]), ("ValueError", "three")
            )
            q = LenLies()
            self.assertEqual((list(q), [v for v in q]), ([1, 2, 3], [1, 2, 3]))
            self.assertEqual((3 in q, 9 in q), (True, False))


class TheGeneratorItself(unittest.TestCase):
    def test_its_frame_and_methods(self):
        for _ in range(ROUNDS):
            q = Wraps([10, 20, 30, 40, 50])
            it = iter(q)
            self.assertEqual(type(it).__name__, "generator")
            self.assertEqual((next(it), next(it)), (10, 20))
            local = it.gi_frame.f_locals
            self.assertEqual((local["i"], local["v"]), (1, 20))
            self.assertEqual((next(it), it.send(None)), (30, 40))
            # Suspended on the walk's `yield v`, five lines into the body.
            self.assertEqual(it.gi_frame.f_lineno - it.gi_code.co_firstlineno, 5)
            q.xs.append(60)
            self.assertEqual(list(it), [50, 60])

    def test_its_states(self):
        for _ in range(ROUNDS):
            g = iter(Wraps([1, 2]))
            self.assertEqual(inspect.getgeneratorstate(g), "GEN_CREATED")
            next(g)
            self.assertEqual(inspect.getgeneratorstate(g), "GEN_SUSPENDED")
            self.assertIsNotNone(g.gi_frame)
            next(g)
            self.assertEqual(next(g, "end"), "end")
            self.assertEqual(inspect.getgeneratorstate(g), "GEN_CLOSED")
            self.assertIsNone(g.gi_frame)
            g = iter(Wraps([]))
            self.assertEqual(next(g, "empty"), "empty")
            self.assertEqual(inspect.getgeneratorstate(g), "GEN_CLOSED")

    def test_partial_consumers(self):
        for _ in range(ROUNDS):
            g = iter(Wraps([5, 6, 7]))
            self.assertEqual(list(itertools.islice(g, 2)), [5, 6])
            self.assertEqual((list(g), list(g)), ([7], []))
            g = iter(Wraps([5, 6, 7]))
            self.assertEqual(list(zip(g, g)), [(5, 6)])

    def test_changes_between_steps(self):
        for _ in range(ROUNDS):
            q = Wraps([10, 20, 30])
            it = iter(q)
            next(it)
            next(it)
            q.xs[:] = [1]
            self.assertEqual(list(it), [])

    def test_throw_and_close(self):
        for _ in range(ROUNDS):
            it = iter(Wraps([1, 2, 3]))
            next(it)
            with self.assertRaises(KeyError):
                it.throw(KeyError("k"))
            self.assertEqual(list(it), [])
            it = iter(Wraps([1, 2, 3]))
            next(it)
            next(it)
            it.close()
            self.assertEqual(list(it), [])
            # The body's handler takes a thrown `IndexError` as the end.
            it = iter(Wraps([1, 2, 3]))
            next(it)
            with self.assertRaises(StopIteration):
                it.throw(IndexError)

    def test_a_getitem_swapped_between_steps(self):
        class Swapped(Sequence):
            def __init__(self):
                self.xs = [1, 2, 3, 4, 5, 6]

            def __len__(self):
                return 6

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

    def test_the_frame_lets_go_of_an_item_as_it_takes_the_next(self):
        log = []

        class Item:
            def __init__(self, k):
                self.k = k

            def __del__(self):
                log.append(self.k)

        for _ in range(ROUNDS):
            del log[:]
            q = Wraps([Item(i) for i in range(4)])
            it = iter(q)
            x = next(it)
            x = next(it)
            del q.xs[0]
            log.append("a")
            x = next(it)
            log.append("b")
            del x, it, q
            self.assertEqual(log, [0, "a", "b", 3, 2, 1])


class HandWrittenWalks(unittest.TestCase):
    def test_the_same_loop_in_a_plain_function(self):
        ns = {}
        exec(WALK, ns)
        walk = ns["walk"]
        for _ in range(ROUNDS):
            self.assertEqual(list(walk(Plain([1, 2, 3]))), [1, 2, 3])
            self.assertEqual([v for v in walk(Plain((4, 5)))], [4, 5])
            self.assertEqual(list(walk(Plain([]))), [])
            # A receiver that is no instance at all.
            self.assertEqual(list(walk([7, 8])), [7, 8])

    def test_a_handler_that_names_another_class(self):
        ns = {"IndexError": KeyError}
        exec(WALK, ns)
        walk = ns["walk"]
        for _ in range(ROUNDS):
            for drain in (list, lambda g: [v for v in g]):
                self.assertEqual(
                    outcome(lambda: drain(walk(Plain([1, 2])))),
                    ("IndexError", "list index out of range"),
                )


class Dicts:
    __slots__ = ("d",)

    def __init__(self):
        self.d = {"a": 1, 2: "two", (1, 2): "pair"}

    def __getitem__(self, k):
        return self.d[k]


class Tuples:
    def __init__(self):
        self.t = (10, 20, 30)

    def __getitem__(self, i):
        return self.t[i]


class OnTheClass:
    xs = [7, 8, 9]

    def __getitem__(self, i):
        return self.xs[i]


class ThroughAProperty:
    def __init__(self):
        self._xs = [1, 2, 3]
        self.reads = 0

    @property
    def xs(self):
        self.reads += 1
        return self._xs

    def __getitem__(self, i):
        return self.xs[i]


class Watched:
    log = []

    def __init__(self):
        self.xs = [1, 2, 3]

    def __getattribute__(self, name):
        if name == "xs":
            Watched.log.append(name)
        return object.__getattribute__(self, name)

    def __getitem__(self, i):
        return self.xs[i]


class IntSub(int):
    pass


def probe(o, keys):
    got = []
    for k in keys:
        try:
            got.append(o[k])
        except Exception as e:
            got.append(type(e).__name__)
    return got


class DelegatingSubscripts(unittest.TestCase):
    def test_a_dict_field(self):
        for _ in range(ROUNDS):
            self.assertEqual(
                probe(Dicts(), ["a", 2, (1, 2), "zz", 3, 2.0, True, None, [1]]),
                [1, "two", "pair", "KeyError", "KeyError", "two", "KeyError", "KeyError", "TypeError"],
            )

    def test_a_tuple_field(self):
        keys = [0, -1, 2, 3, -4, True, 1.0, "a", slice(0, 2), IntSub(1), 10**30]
        for _ in range(ROUNDS):
            t = Tuples()
            self.assertEqual(
                probe(t, keys),
                [10, 30, 30, "IndexError", "IndexError", 20, "TypeError", "TypeError", (10, 20), 20, "IndexError"],
            )
            self.assertEqual(list(t), [10, 20, 30])

    def test_a_class_attribute_and_its_instance_shadow(self):
        for _ in range(ROUNDS):
            c = OnTheClass()
            self.assertEqual(probe(c, [0, 2, -3, 5]), [7, 9, 7, "IndexError"])
            self.assertEqual(list(c), [7, 8, 9])
            c.xs = "abc"
            self.assertEqual(probe(c, [0, 2, 3]), ["a", "c", "IndexError"])
            self.assertEqual(list(c), ["a", "b", "c"])

    def test_a_property_runs_at_every_read(self):
        for _ in range(ROUNDS):
            p = ThroughAProperty()
            self.assertEqual(probe(p, [0, 1, 2, 9]), [1, 2, 3, "IndexError"])
            self.assertEqual(p.reads, 4)
            self.assertEqual(list(p), [1, 2, 3])
            self.assertEqual(p.reads, 8)

    def test_a_class_getattribute_runs_at_every_read(self):
        for _ in range(ROUNDS):
            del Watched.log[:]
            w = Watched()
            self.assertEqual(probe(w, [0, 1, 7]), [1, 2, "IndexError"])
            self.assertEqual(list(w), [1, 2, 3])
            self.assertEqual(len(Watched.log), 7)


if __name__ == "__main__":
    unittest.main()
