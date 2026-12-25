"""Sets whose keys compare in Python: an __eq__ that raises leaves the set as
it was, and one that reads or changes the set works on it."""

import unittest


class Rude:
    def __hash__(self):
        return 5

    def __eq__(self, other):
        raise ValueError("no comparison")


class Acts:
    """Equal to nothing but itself, and runs `act` whenever it's compared."""

    def __init__(self, act):
        self.act = act

    def __hash__(self):
        return 5

    def __eq__(self, other):
        self.act()
        return False


class Number:
    def __init__(self, n):
        self.n = n

    def __hash__(self):
        return self.n % 7

    def __eq__(self, other):
        return isinstance(other, Number) and other.n == self.n


class SetKeys(unittest.TestCase):
    def test_a_comparison_that_raises(self):
        for _ in range(200):
            s = {1, 5}
            for use in (s.add, s.discard, s.remove, s.__contains__, frozenset(s).__contains__):
                with self.assertRaisesRegex(ValueError, "no comparison"):
                    use(Rude())
                self.assertEqual(s, {1, 5})
            with self.assertRaises(ValueError):
                Rude() in s
            self.assertEqual(len(s), 2)

    def test_a_stored_key_that_raises(self):
        for _ in range(200):
            rude = Rude()
            s = {1, rude}
            for use in (s.add, s.discard, s.remove, s.__contains__):
                with self.assertRaisesRegex(ValueError, "no comparison"):
                    use(5)
                self.assertEqual(len(s), 2)
            self.assertIn(rude, s)
            s.add(rude)
            s.add(6)
            self.assertEqual(len(s), 3)
            s.remove(rude)
            self.assertEqual(s, {1, 6})

    def test_a_comparison_that_uses_the_set(self):
        for i in range(200):
            for act, sizes in (
                (lambda: 5 in s, (3, 2, 2)),
                (lambda: s.add(7), (4, 3, 3)),
                (lambda: s.clear(), (1, 0, 0)),
                (lambda: s.discard(1), (2, 1, 1)),
                (lambda: s.update(range(100, 130)), (33, 32, 32)),
                (lambda: list(s), (3, 2, 2)),
            ):
                s = {1, 5}
                s.add(Acts(act))
                got = [len(s)]
                s = {1, 5}
                self.assertNotIn(Acts(act), s)
                got.append(len(s))
                s = {1, 5}
                self.assertIsNone(s.discard(Acts(act)))
                got.append(len(s))
                self.assertEqual(tuple(got), sizes)

    def test_equal_keys(self):
        for i in range(300):
            first, again = Number(i), Number(i)
            s = {first, Number(i + 7), "a", i}
            s.add(again)
            self.assertEqual(len(s), 4)
            self.assertIs([x for x in s if x == again][0], first)
            self.assertIn(again, s)
            self.assertNotIn(Number(i + 14), s)
            self.assertIn(again, frozenset(s))
            s.remove(again)
            self.assertNotIn(first, s)
            with self.assertRaises(KeyError) as caught:
                s.remove(again)
            self.assertIs(caught.exception.args[0], again)
            s.discard(again)
            self.assertEqual(len(s), 3)

    def test_sets_as_keys(self):
        inner = frozenset({1, 2})
        s = {inner, 3}
        self.assertIn({1, 2}, s)
        self.assertNotIn({1}, s)
        self.assertRaises(TypeError, s.add, {1, 2})
        self.assertRaises(TypeError, s.discard, [1])
        self.assertRaises(TypeError, s.__contains__, (1, []))
        s.discard({1, 2})
        self.assertEqual(s, {3})

    def test_a_removed_key_is_let_go_of_last(self):
        found = []

        class Late:
            def __del__(self):
                found.append(len(s))

        s = {1, 2}
        late = Late()
        s.add(late)
        late = [late]
        s.discard(late[0])
        late.clear()
        self.assertEqual(found, [2])


if __name__ == "__main__":
    unittest.main()
