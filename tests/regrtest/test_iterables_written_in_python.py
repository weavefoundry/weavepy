"""Built-ins over objects whose `__iter__` is written in Python: generators
(also ones delegating by `yield from`), plain `iter(...)` answers, iterators
of their own, and classes with only `__getitem__`; and what is left running
when a built-in stops early."""

import itertools
import sys
import unittest

ROUNDS = 400


class Gen:
    def __init__(self, *v):
        self.v = list(v)

    def __iter__(self):
        for x in self.v:
            yield x


class Wrap(Gen):
    def __iter__(self):
        return iter(self.v)


class From(Gen):
    def __iter__(self):
        yield from self.v


class Deep(Gen):
    def __iter__(self):
        yield from From(*self.v)


class Steps:
    def __init__(self, v):
        self.v = v
        self.i = 0

    def __iter__(self):
        return self

    def __next__(self):
        if self.i >= len(self.v):
            raise StopIteration
        self.i += 1
        return self.v[self.i - 1]


class Own(Gen):
    def __iter__(self):
        return Steps(self.v)


class Seq:
    def __init__(self, *v):
        self.v = list(v)

    def __getitem__(self, i):
        return self.v[i]


KINDS = (Gen, Wrap, From, Deep, Own, Seq)


def uses(o, p):
    out = []
    out.append([(i, x) for i, x in enumerate(o)])
    out.append([(i, x) for i, x in enumerate(o, 5)])
    out.append([(a, b) for a, b in zip(o, p)])
    out.append([x for x in map(str, o)])
    out.append(list(o) + list(tuple(o)) + sorted(o, reverse=True))
    out.append((set(o), frozenset(o), dict.fromkeys(o), dict(zip(o, p))))
    out.append((sum(o), sum(o, 10), min(o), max(o), max(o, key=lambda x: -x)))
    out.append((any(o), all(o), 2 in o, 9 in o, 9 not in o))
    out.append((next(iter(o)), list(itertools.islice(o, 2))))
    out.append(list(itertools.chain(o, p)) + list(filter(None, o)))
    out.append(",".join(map(str, o)))
    a, *b = o
    out.append((a, b, [*o, *p]))
    x = [0]
    x.extend(o)
    x += p
    out.append(x)
    return out


class Log:
    def __init__(self):
        self.seen = []


def guarded(log, v):
    try:
        for x in v:
            yield x
    finally:
        log.seen.append("closed")


class Guarded:
    def __init__(self, log, *v):
        self.log = log
        self.v = v

    def __iter__(self):
        yield from guarded(self.log, self.v)


class Catches(Guarded):
    def __iter__(self):
        try:
            yield from self.v
        except GeneratorExit:
            self.log.seen.append("exit")
            raise


class Closes:
    """An iterator with a `close` of its own."""

    def __init__(self, log):
        self.log = log

    def __iter__(self):
        return self

    def __next__(self):
        return 1

    def close(self):
        self.log.seen.append("close")


class Delegates:
    def __init__(self, log):
        self.log = log

    def __iter__(self):
        yield from Closes(self.log)


def first_true(o):
    return any(o)


def holds(o, x):
    return x in o


class IterablesInPython(unittest.TestCase):
    def test_every_use(self):
        want = uses([1, 2, 3], (4, 5, 6))
        for _ in range(ROUNDS // 4):
            for k in KINDS:
                self.assertEqual(uses(k(1, 2, 3), k(4, 5, 6)), want, k)

    def test_what_stops_early_closes(self):
        for _ in range(ROUNDS):
            for k in (Guarded, Catches, Delegates):
                log = Log()
                o = k(log, 0, 1, 2) if k is not Delegates else k(log)
                want = {Guarded: "closed", Catches: "exit",
                        Delegates: "close"}[k]
                self.assertTrue(first_true(o))
                self.assertEqual(log.seen, [want])
                self.assertTrue(holds(o, 1))
                self.assertEqual(log.seen, [want] * 2)
                self.assertIs(next(iter(o)) in (0, 1), True)
                self.assertEqual(log.seen, [want] * 3)
                g = iter(o)
                next(g)
                g.close()
                self.assertEqual(log.seen, [want] * 4)
                self.assertRaises(StopIteration, next, g)

    def test_a_delegate_held_elsewhere(self):
        def outer(inner):
            yield from inner

        for _ in range(ROUNDS):
            inner = (x for x in range(9))
            g = outer(outer(inner))
            self.assertEqual(next(g), 0)
            del g
            self.assertIsNone(inner.gi_frame)
            self.assertEqual(list(inner), [])
            it = iter([1, 2, 3])
            g = outer(it)
            self.assertEqual(next(g), 1)
            del g
            self.assertEqual(list(it), [2, 3])

    def test_references(self):
        x = object()

        def outer(v):
            yield from v

        before = sys.getrefcount(x)
        for _ in range(ROUNDS):
            any(Deep(x, x))
            g = outer(outer([x, x]))
            next(g)
            del g
            x in From(1, x, 2)
        self.assertEqual(sys.getrefcount(x), before)

    def test_length_is_asked_for_by_list_alone(self):
        calls = []

        class Sized(Gen):
            def __len__(self):
                calls.append("len")
                return 3

        for _ in range(ROUNDS // 4):
            o = Sized(1, 2, 3)
            del calls[:]
            self.assertEqual(list(o), [1, 2, 3])
            self.assertEqual(calls, ["len"])
            self.assertEqual((set(o), sum(o), 3 in o), ({1, 2, 3}, 6, True))
            self.assertEqual(calls, ["len"])

    def test_a_class_that_changes(self):
        class Changes(Gen):
            pass

        def use(o):
            return list(o), 7 in o, sum(o), any(o), list(enumerate(o))

        o = Changes(0, 2)
        for _ in range(ROUNDS):
            got = use(o)
        self.assertEqual(got, ([0, 2], False, 2, True, [(0, 0), (1, 2)]))
        Changes.__contains__ = lambda self, x: True
        self.assertTrue(use(o)[1])
        del Changes.__contains__
        Changes.__iter__ = lambda self: iter((7,))
        self.assertEqual(use(o), ([7], True, 7, True, [(0, 7)]))
        Changes.__iter__ = lambda self: 5
        for f in (list, sum, any, enumerate, iter, set):
            self.assertRaises(TypeError, f, o)
        Changes.__iter__ = None
        for f in (list, sum, any, enumerate, iter, set):
            self.assertRaises(TypeError, f, o)
        with self.assertRaises(TypeError):
            1 in o

    def test_errors_come_out(self):
        class Fails:
            def __iter__(self):
                yield 1
                raise KeyError("late")

        class Never:
            def __iter__(self):
                raise KeyError("at once")

        for _ in range(ROUNDS // 4):
            for o in (Fails(), Never()):
                for f in (list, tuple, set, sum, min, dict.fromkeys,
                          lambda o: 5 in o, lambda o: any(x > 1 for x in o),
                          lambda o: list(enumerate(o)),
                          lambda o: [*o], lambda o: dict(zip(o, [1, 2]))):
                    self.assertRaises(KeyError, f, o)


if __name__ == "__main__":
    unittest.main()
