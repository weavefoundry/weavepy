"""`except E as name:` clauses whose body never reads the name run like
clauses that bind nothing; the name must still end unbound, an old value it
held must be released while the exception is handled, and the exception
itself must die after the clause, as CPython orders them."""

import sys
import unittest


D = {}


class Tracked(Exception):
    seen = []

    def __del__(self):
        Tracked.seen.append(sys.exception())


class Old:
    seen = []

    def __del__(self):
        Old.seen.append(sys.exception())


def missing_key():
    try:
        return D["nope"]
    except KeyError as e:
        return None


def default_on_miss(x):
    try:
        x = D["nope"]
    except KeyError as e:
        x = 0
    return x


def name_unbound_after():
    try:
        D["nope"]
    except KeyError as e:
        pass
    try:
        e  # noqa: F821
    except UnboundLocalError:
        return "unbound"
    return "bound"


def name_had_value():
    e = 5
    try:
        D["nope"]
    except KeyError as e:
        pass
    return "e" in locals()


def name_held_finalizable():
    e = Old()
    try:
        D["nope"]
    except KeyError as e:
        pass
    return "e" in locals()


def tuple_of_classes(i):
    try:
        return [1][i]
    except (KeyError, IndexError) as err:
        return -1


def counts(n):
    hits = 0
    for i in range(n):
        try:
            D[i]
        except KeyError as err:
            hits += 1
    return hits


def raise_tracked():
    try:
        raise Tracked("x")
    except Tracked as e:
        r = 1
    return r


def reads_name():
    try:
        D["nope"]
    except KeyError as e:
        return e.args


class BlindExceptUnusedNameTests(unittest.TestCase):
    def test_results(self):
        for _ in range(300):
            self.assertIsNone(missing_key())
            self.assertEqual(default_on_miss(5), 0)
            self.assertEqual(tuple_of_classes(3), -1)
            self.assertEqual(tuple_of_classes(0), 1)
        self.assertEqual(counts(2000), 2000)
        self.assertEqual(reads_name(), ("nope",))

    def test_name_is_unbound_after(self):
        for _ in range(300):
            self.assertEqual(name_unbound_after(), "unbound")
            self.assertFalse(name_had_value())

    def test_old_value_released_while_handling(self):
        Old.seen.clear()
        for _ in range(200):
            self.assertFalse(name_held_finalizable())
        self.assertEqual(len(Old.seen), 200)
        self.assertTrue(all(isinstance(x, KeyError) for x in Old.seen))

    def test_exception_dies_after_clause(self):
        Tracked.seen.clear()
        for _ in range(200):
            self.assertEqual(raise_tracked(), 1)
        self.assertEqual(len(Tracked.seen), 200)
        self.assertTrue(all(x is None for x in Tracked.seen))
        self.assertIsNone(sys.exception())


if __name__ == "__main__":
    unittest.main()
