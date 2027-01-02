"""Errors that pass clauses which don't take them, or a comprehension.

A clause that never looks at its exception runs with none handled, also when
it isn't the first of its handler, or when the error comes out of a
comprehension. An error that no clause of a function takes leaves it with
none of them run.
"""

import sys
import traceback
import unittest

ROUNDS = 400


def second(x):
    try:
        return x + "a"
    except KeyError:
        return 1
    except TypeError:
        return 2


def third(x):
    r = 0
    try:
        r = [][x]
    except KeyError:
        r = 1
    except (ValueError, TypeError):
        r = 2
    except IndexError:
        r += 3
    return r


def bare(x):
    n = 0
    try:
        1 < x
    except KeyError:
        n += 1
    except ZeroDivisionError as e:
        n += 2
    except:
        n += 3
    return n


def passes(x):
    try:
        return x + "a"
    except KeyError:
        return 1
    except ValueError as e:
        return e


def outer(x):
    try:
        try:
            passes(x)
        except KeyError:
            return 1
        except IndexError:
            return 2
    except TypeError:
        return x


def comp(xs, a):
    x = 7
    r = a
    try:
        r = [x < a for x in xs]
    except TypeError:
        pass
    return x, r


def comp_two(xs, a):
    x = y = 7
    try:
        return {x: y + a for x in xs for y in xs}
    except KeyError:
        return 0
    except TypeError:
        y = None
    return x, y


def comp_reads(xs, a):
    x = 7
    try:
        return {x + a for x in xs}
    except TypeError:
        return x


def comp_deep(xs, a):
    x = 7
    try:
        return [a, len(xs), [x + a for x in xs], x]
    except TypeError:
        return x, a


def comp_in_loop(rows, a):
    n = 0
    for row in rows:
        try:
            n += len([v + a for v in row])
        except TypeError:
            continue
        n += 1
    return n


def comp_passes(xs, a):
    x = [7]
    return [x + a for x in xs]


def comp_nested(xs, a):
    try:
        return [[x + y + a for x in xs] for y in xs]
    except TypeError:
        return 5


def comp_finally(xs, a, log):
    try:
        return [x + a for x in xs]
    finally:
        log.append(a)


def comp_named(xs, a):
    x = 1
    try:
        return [x + a for x in xs]
    except TypeError as x:
        pass
    try:
        return x
    except UnboundLocalError:
        return "unbound"


def comp_overwrites(xs, a):
    x = 1
    try:
        return [x + a for x in xs]
    except TypeError:
        x = 2
    return x


def generator(x):
    try:
        yield x + "a"
    except KeyError:
        yield 1
    except ValueError:
        yield 2


class PassingTests(unittest.TestCase):
    def test_later_clauses(self):
        for i in range(ROUNDS):
            self.assertEqual(
                (second(i), third(i), bare("a"), outer(i)), (2, 3, 3, i))
            self.assertIsNone(sys.exception())

    def test_no_clause_takes_it(self):
        for i in range(ROUNDS):
            try:
                passes(i)
            except TypeError as e:
                error = e
            self.assertIsNone(error.__context__)
            found = traceback.extract_tb(error.__traceback__)
            self.assertEqual([f.name for f in found],
                             ["test_no_clause_takes_it", "passes"])
            self.assertEqual(
                found[1].lineno, passes.__code__.co_firstlineno + 2)
            self.assertEqual(
                error.__traceback__.tb_next.tb_frame.f_locals, {"x": i})

    def test_out_of_a_generator(self):
        for i in range(ROUNDS):
            for take in (list, next, sum):
                g = generator(i)
                with self.assertRaises(TypeError):
                    take(g)
                self.assertIsNone(g.gi_frame)

    def test_comprehensions(self):
        xs = [1, 2, 3]
        for i in range(ROUNDS):
            self.assertEqual(comp(xs, "a"), (7, "a"))
            self.assertEqual(comp(xs, 2), (7, [True, False, False]))
            self.assertEqual(comp_two(xs, "a"), (7, None))
            self.assertEqual(comp_reads(xs, "a"), 7)
            self.assertEqual(comp_deep(xs, "a"), (7, "a"))
            self.assertEqual(comp_in_loop([xs, ["b"], xs], 1), 8)
            self.assertEqual(comp_nested(xs, "a"), 5)
            self.assertEqual(comp_named(xs, "a"), "unbound")
            self.assertEqual(comp_overwrites(xs, "a"), 2)
            log = []
            with self.assertRaises(TypeError):
                comp_finally(xs, "a", log)
            self.assertEqual(log, ["a"])

    def test_comprehension_that_raises_out(self):
        for i in range(ROUNDS):
            try:
                comp_passes([i], "a")
            except TypeError as e:
                frame = e.__traceback__.tb_next.tb_frame
                self.assertIsNone(e.__traceback__.tb_next.tb_next)
                self.assertEqual(frame.f_locals,
                                 {"xs": [i], "a": "a", "x": [7]})
                self.assertEqual(e.__traceback__.tb_next.tb_lineno,
                                 comp_passes.__code__.co_firstlineno + 2)
            else:
                self.fail("nothing raised")

    def test_unset_target(self):
        def function(xs, a):
            try:
                return [v + a for v in xs]
            except TypeError:
                pass
            if a is None:
                v = 1
            try:
                return v
            except UnboundLocalError:
                return 3

        for i in range(ROUNDS):
            self.assertEqual(function([1, 2], "a"), 3)

    def test_what_was_collected_is_released(self):
        class Item:
            def __init__(self):
                count[0] += 1

            def __del__(self):
                count[0] -= 1

            def __add__(self, other):
                if other > 2:
                    raise ValueError
                return Item()

        def function(n):
            v = item
            try:
                return [v + k for k in range(n) for v in [Item()]]
            except ValueError:
                pass
            return v is item

        count = [0]
        item = Item()
        for i in range(ROUNDS):
            self.assertIs(function(6), True)
            self.assertEqual(count[0], 1)

    def test_classes_that_change(self):
        kinds = [TypeError, KeyError]

        def function(x):
            kind = kinds[x & 1]
            try:
                return [v + "a" for v in (x,)]
            except kind:
                return 1

        for i in range(ROUNDS):
            self.assertEqual(function(2), 1)
        for i in range(ROUNDS):
            with self.assertRaises(TypeError):
                function(3)


if __name__ == "__main__":
    unittest.main()
