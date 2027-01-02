"""Closing generators suspended inside except clauses, and raises from
__getitem__ that the caller's clause swallows.

A generator suspended at a yield inside ``try: ... except SomeError:``
finishes without running anything when it's closed or dropped, as long as
no clause it would pass through can catch ``GeneratorExit``. Clauses that
can (bare, ``BaseException``, ``GeneratorExit``, a name rebound to one of
them), ``finally`` blocks, ``with`` blocks, and names that don't resolve
still run as a thrown ``GeneratorExit`` runs them. A ``__getitem__`` that
raises into a caller's clause that ignores the exception ends the caller's
loop as a call's raise does. ``list(chain(...))`` over plain sequences
collects in one step, and never consumes part of a chain it can't finish.
``sum()`` of a float array adds off its buffer as CPython's float loop does.
``list()`` and ``tuple()`` of a struct unpack iterator, an array or a deque
collect at once, and a held unpack iterator is drained exactly once.
"""

import gc
import math
import struct
import unittest
from collections import deque
from array import array
from fractions import Fraction
from collections.abc import Sequence
from itertools import chain

ROUNDS = 300
CATCH = IndexError


class Noisy:
    def __init__(self, log, name):
        self.log = log
        self.name = name

    def __del__(self):
        self.log.append("del " + self.name)


class CM:
    def __init__(self, log):
        self.log = log

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.log.append("exit " + exc[0].__name__)
        return False


def gen_index(log):
    keep = Noisy(log, "local")
    try:
        yield 1
        yield 2
    except IndexError:
        log.append("caught")
    log.append("after")


def gen_tuple(log):
    try:
        yield 1
    except (KeyError, IndexError, ValueError):
        log.append("caught")


def gen_two_clauses(log):
    try:
        yield 1
    except KeyError:
        log.append("key")
    except Exception:
        log.append("exception")


def gen_base(log):
    try:
        yield 1
    except (IndexError, BaseException):
        log.append("base")
        raise


def gen_exit(log):
    try:
        yield 1
    except GeneratorExit:
        log.append("exit")
        raise


def gen_bare(log):
    try:
        yield 1
    except:  # noqa: E722
        log.append("bare")
        raise


def gen_finally(log):
    try:
        try:
            yield 1
        except IndexError:
            log.append("caught")
    finally:
        log.append("finally")


def gen_with(log):
    with CM(log):
        try:
            yield 1
        except IndexError:
            log.append("caught")


def gen_undefined(log):
    try:
        yield 1
    except UndefinedNameForGenClose:  # noqa: F821
        log.append("caught")


NOT_A_CLASS = 42


def gen_not_class(log):
    try:
        yield 1
    except NOT_A_CLASS:
        log.append("caught")


def gen_rebound(log):
    try:
        yield 1
    except CATCH:
        log.append("rebound")
        raise


def gen_loop(log, items):
    for x in items:
        try:
            yield x
        except LookupError:
            log.append("caught")
    log.append("done")


def gen_in_except(log):
    try:
        raise KeyError("k")
    except KeyError:
        try:
            yield 1
        except IndexError:
            log.append("inner")
    log.append("after")


def gen_ignores(log):
    try:
        yield 1
    except BaseException:
        log.append("ignored")
    yield 2


class ClosePassThroughTests(unittest.TestCase):
    def test_except_clause_close(self):
        for _ in range(ROUNDS):
            log = []
            g = gen_index(log)
            self.assertEqual(next(g), 1)
            self.assertIsNone(g.close())
            self.assertEqual(log, ["del local"])
            self.assertIsNone(g.gi_frame)
            self.assertFalse(g.gi_running)
            self.assertIsNone(g.close())
            with self.assertRaises(StopIteration):
                next(g)

    def test_except_clause_drop(self):
        for _ in range(ROUNDS):
            log = []
            g = gen_index(log)
            next(g)
            del g
            gc.collect()
            self.assertEqual(log, ["del local"])

    def test_for_break_drops(self):
        for _ in range(ROUNDS):
            log = []
            for x in gen_index(log):
                break
            self.assertEqual(x, 1)
            self.assertEqual(log, ["del local"])

    def test_tuple_and_two_clauses(self):
        for gen in (gen_tuple, gen_two_clauses):
            for _ in range(ROUNDS):
                log = []
                g = gen(log)
                next(g)
                g.close()
                self.assertEqual(log, [], gen.__name__)

    def test_clauses_that_catch_exit_run(self):
        expect = {gen_base: ["base"], gen_exit: ["exit"], gen_bare: ["bare"]}
        for gen, want in expect.items():
            for _ in range(ROUNDS):
                log = []
                g = gen(log)
                next(g)
                g.close()
                self.assertEqual(log, want, gen.__name__)

    def test_finally_and_with_run(self):
        for _ in range(ROUNDS):
            log = []
            g = gen_finally(log)
            next(g)
            g.close()
            self.assertEqual(log, ["finally"])
            log = []
            g = gen_with(log)
            next(g)
            g.close()
            self.assertEqual(log, ["exit GeneratorExit"])

    def test_undefined_name_raises(self):
        for _ in range(ROUNDS // 10):
            g = gen_undefined([])
            next(g)
            with self.assertRaises(NameError) as cm:
                g.close()
            self.assertIsInstance(cm.exception.__context__, GeneratorExit)

    def test_not_a_class_raises(self):
        for _ in range(ROUNDS // 10):
            g = gen_not_class([])
            next(g)
            with self.assertRaises(TypeError) as cm:
                g.close()
            self.assertIsInstance(cm.exception.__context__, GeneratorExit)

    def test_rebound_global(self):
        global CATCH
        try:
            for _ in range(ROUNDS):
                log = []
                g = gen_rebound(log)
                next(g)
                g.close()
                self.assertEqual(log, [])
            for catch in (GeneratorExit, BaseException, IndexError):
                CATCH = catch
                log = []
                g = gen_rebound(log)
                next(g)
                g.close()
                self.assertEqual(log, [] if catch is IndexError else ["rebound"])
        finally:
            CATCH = IndexError

    def test_loop_with_iterator_on_stack(self):
        for _ in range(ROUNDS):
            log = []
            items = [Noisy(log, "a"), Noisy(log, "b")]
            g = gen_loop(log, iter(items))
            first = next(g)
            self.assertEqual(first.name, "a")
            del items, first
            g.close()
            self.assertEqual(log, ["del b", "del a"])

    def test_yield_inside_except_body(self):
        for _ in range(ROUNDS):
            log = []
            g = gen_in_except(log)
            next(g)
            g.close()
            self.assertEqual(log, [])

    def test_ignoring_generator(self):
        for _ in range(ROUNDS // 10):
            log = []
            g = gen_ignores(log)
            next(g)
            with self.assertRaises(RuntimeError):
                g.close()
            self.assertEqual(log, ["ignored"])

    def test_throw_still_caught(self):
        for _ in range(ROUNDS):
            log = []
            g = gen_index(log)
            next(g)
            with self.assertRaises(StopIteration):
                g.throw(IndexError)
            self.assertEqual(log, ["caught", "after", "del local"])


class Raising(Sequence):
    def __init__(self, n):
        self.n = n

    def __len__(self):
        return self.n

    def __getitem__(self, i):
        if i >= self.n:
            raise IndexError(i)
        return i * 10


class Delegating(Sequence):
    def __init__(self, items):
        self.items = items

    def __len__(self):
        return len(self.items)

    def __getitem__(self, i):
        return self.items[i]


class Logged:
    def __init__(self, log):
        self.log = log

    def __getitem__(self, i):
        if i >= 2:
            self.log.append("raise %d" % i)
            raise KeyError(i)
        return i


def first_missing(seq):
    i = 0
    while True:
        try:
            seq[i]
        except IndexError:
            return i
        i += 1


def count_until(obj):
    n = 0
    try:
        while True:
            obj[n]
            n += 1
    except KeyError:
        pass
    return n


class SubscriptRaiseTests(unittest.TestCase):
    def test_sequence_iteration(self):
        r, d = Raising(3), Delegating((1, 2, 3))
        for _ in range(ROUNDS):
            self.assertEqual(list(r), [0, 10, 20])
            self.assertEqual(list(d), [1, 2, 3])
            self.assertIn(20, r)
            self.assertNotIn(5, r)
            self.assertIn(1, d)
            self.assertNotIn(5, d)
            self.assertEqual(r.index(10), 1)
            self.assertEqual(d.count(2), 1)
            self.assertEqual(list(reversed(r)), [20, 10, 0])

    def test_caller_clause_swallows(self):
        r = Raising(4)
        for _ in range(ROUNDS):
            self.assertEqual(first_missing(r), 4)

    def test_other_errors_propagate(self):
        r = Raising(2)
        for _ in range(ROUNDS // 10):
            with self.assertRaises(TypeError):
                first_missing(r)[0]
            with self.assertRaises(KeyError):
                {}[first_missing(r)]

    def test_key_error_loop(self):
        for _ in range(ROUNDS):
            log = []
            self.assertEqual(count_until(Logged(log)), 2)
            self.assertEqual(log, ["raise 2"])

    def test_dict_subclass_missing(self):
        class D(dict):
            def __missing__(self, key):
                raise KeyError(key)

        d = D(a=1)
        for _ in range(ROUNDS):
            try:
                d["b"]
            except KeyError:
                hit = False
            else:
                hit = True
            self.assertFalse(hit)
            self.assertEqual(d["a"], 1)


class ChainCollectTests(unittest.TestCase):
    def test_lists_and_rows(self):
        xs, ys = [1, 2, 3], (4, 5)
        mat = [[1, 2], [3], [], [4, 5, 6]]
        for _ in range(ROUNDS):
            self.assertEqual(list(chain(xs, ys)), [1, 2, 3, 4, 5])
            self.assertEqual(list(chain.from_iterable(mat)), [1, 2, 3, 4, 5, 6])
            self.assertEqual(tuple(chain(xs, "ab", range(2))), (1, 2, 3, "a", "b", 0, 1))
            self.assertEqual(list(chain()), [])
            self.assertEqual(list(chain([], ())), [])

    def test_partly_consumed(self):
        xs, ys = [1, 2, 3], [4, 5]
        for _ in range(ROUNDS):
            c = chain(xs, ys)
            self.assertEqual(next(c), 1)
            self.assertEqual(list(c), [2, 3, 4, 5])
            self.assertEqual(list(c), [])
            c = chain(range(5), ys)
            next(c)
            self.assertEqual(list(c), [1, 2, 3, 4, 4, 5])

    def test_other_iterables_mid_chain(self):
        for _ in range(ROUNDS):
            log = []

            def gen():
                log.append("gen")
                yield 2
                yield 3

            self.assertEqual(list(chain([1], gen(), [4])), [1, 2, 3, 4])
            self.assertEqual(log, ["gen"])
            self.assertEqual(list(chain([1], {5: 0}, iter([6]))), [1, 5, 6])
            self.assertEqual(list(chain.from_iterable(([1], (2,), iter([3])))), [1, 2, 3])

    def test_errors_mid_chain(self):
        for _ in range(ROUNDS // 10):
            c = chain([1, 2], 5, [3])
            with self.assertRaises(TypeError):
                list(c)
            c = chain([1, 2], 5, [3])
            self.assertEqual([next(c), next(c)], [1, 2])
            with self.assertRaises(TypeError):
                next(c)

    def test_items_with_finalizers(self):
        for _ in range(ROUNDS):
            log = []
            r = list(chain([Noisy(log, "a")], [1]))
            self.assertEqual(log, [])
            self.assertEqual(r[1], 1)
            del r
            self.assertEqual(log, ["del a"])
            log = []
            r = list(chain.from_iterable([[Noisy(log, "b"), Noisy(log, "c")]]))
            self.assertEqual([n.name for n in r], ["b", "c"])
            del r
            self.assertEqual(log, ["del c", "del b"])

    def test_ranges(self):
        big = 2 ** 70
        self.assertEqual(list(chain(range(big, big + 2))), [big, big + 1])
        self.assertEqual(list(chain(range(3), range(-1, -4, -1))), [0, 1, 2, -1, -2, -3])
        r = list(chain(range(2), range(2 ** 21)))
        self.assertEqual((len(r), r[-1]), (2 ** 21 + 2, 2 ** 21 - 1))


class ArraySumTests(unittest.TestCase):
    def test_float_arrays(self):
        tenths = array("d", [0.1] * 10)
        for _ in range(ROUNDS):
            self.assertEqual(sum(tenths), 1.0)
            self.assertEqual(sum(tenths, 0.5), 1.5)
            self.assertEqual(sum(array("d", [1e100, 1.0, -1e100, 1.0])), 2.0)
            self.assertEqual(sum(array("f", [0.5, 0.25]), 1), 1.75)
            self.assertEqual(sum(array("d", [2.5]), 3), 5.5)
            self.assertIsInstance(sum(array("d", [2.0]), 3), float)
            self.assertEqual(sum(array("i", [1, 2, 3]), 0.5), 6.5)

    def test_empty_keeps_start(self):
        start = 2.5
        for _ in range(ROUNDS):
            self.assertEqual(sum(array("d"), start), start)
            self.assertIsInstance(sum(array("d"), start), float)
            self.assertEqual(sum(array("d")), 0)
            self.assertIsInstance(sum(array("d")), int)

    def test_signs_and_specials(self):
        neg = array("d", [-0.0])
        self.assertEqual(math.copysign(1.0, sum(neg)), 1.0)
        self.assertEqual(math.copysign(1.0, sum(neg, -0.0)), -1.0)
        self.assertEqual(sum(array("d", [1e308, 1e308])), float("inf"))
        self.assertTrue(math.isnan(sum(array("d", [float("inf"), float("-inf")]))))
        self.assertEqual(sum(array("d", [float("inf"), 1.0])), float("inf"))

    def test_other_starts_and_subclasses(self):
        class Arr(array):
            def __iter__(self):
                return iter([10.0])

        for _ in range(ROUNDS // 10):
            self.assertEqual(sum(array("d", [0.5]), Fraction(1, 2)), 1.0)
            self.assertEqual(sum(Arr("d", [1.0, 2.0])), 10.0)
            self.assertEqual(sum(array("d", [1.0]), True), 2.0)
            with self.assertRaises(TypeError):
                sum(array("d", [1.0]), "x")


class NativeInstanceCollectTests(unittest.TestCase):
    def test_collections(self):
        blob = struct.pack("<4H", 1, 2, 3, 4)
        arr = array("d", [1.5, 2.5])
        dq = deque([1, 2, 3], maxlen=5)
        for _ in range(ROUNDS):
            self.assertEqual(list(struct.iter_unpack("<H", blob)), [(1,), (2,), (3,), (4,)])
            self.assertEqual(tuple(struct.iter_unpack("<2H", blob)), ((1, 2), (3, 4)))
            self.assertEqual(list(arr), [1.5, 2.5])
            self.assertEqual(tuple(arr), (1.5, 2.5))
            self.assertEqual(list(dq), [1, 2, 3])
            self.assertEqual(tuple(dq), (1, 2, 3))

    def test_partly_consumed_unpack(self):
        blob = struct.pack("<4H", 1, 2, 3, 4)
        for _ in range(ROUNDS):
            it = struct.iter_unpack("<H", blob)
            self.assertEqual(next(it), (1,))
            self.assertEqual(list(it), [(2,), (3,), (4,)])
            self.assertEqual(list(it), [])
            self.assertEqual(it.__length_hint__(), 0)

    def test_held_iterator_drained_once(self):
        blob = struct.pack("<3H", 7, 8, 9)
        it = struct.iter_unpack("<H", blob)
        take = lambda: list(it)  # noqa: E731
        out = []
        for _ in range(ROUNDS):
            out.append(take())
        self.assertEqual(out[0], [(7,), (8,), (9,)])
        self.assertEqual(out[1:], [[]] * (ROUNDS - 1))

    def test_subclasses_iterate_their_way(self):
        class Arr(array):
            def __iter__(self):
                return iter([0.0])

        class Dq(deque):
            def __iter__(self):
                return iter("x")

        for _ in range(ROUNDS // 10):
            self.assertEqual(list(Arr("d", [1.0, 2.0])), [0.0])
            self.assertEqual(tuple(Dq([1, 2])), ("x",))


if __name__ == "__main__":
    unittest.main()
