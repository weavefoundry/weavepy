"""Loops over zip, enumerate, and map whose sources are adapters too."""

import unittest

ROUNDS = 300


class AdapterTests(unittest.TestCase):
    def test_pairs(self):
        xs, ys = ["a", "b", "c"], (4, 5, 6)

        def comprehensions():
            return [
                [(p, q) for p, q in zip(range(5), enumerate(xs))],
                [(p, q) for p, q in zip(enumerate(xs), range(2))],
                [(p, q) for p, q in zip(enumerate(xs), enumerate(ys))],
                [(p, q) for p, q in enumerate(enumerate(ys, 2))],
                [(p, q) for p, q in zip(xs, zip(ys, xs))],
                [p for p in zip(xs, enumerate(zip(ys, ys)))],
                [(p, q) for p, (q, r) in enumerate(enumerate(xs))],
                list(zip(xs, enumerate(ys))),
            ]

        expected = [
            [(0, (0, "a")), (1, (1, "b")), (2, (2, "c"))],
            [((0, "a"), 0), ((1, "b"), 1)],
            [((0, "a"), (0, 4)), ((1, "b"), (1, 5)), ((2, "c"), (2, 6))],
            [(0, (2, 4)), (1, (3, 5)), (2, (4, 6))],
            [("a", (4, "a")), ("b", (5, "b")), ("c", (6, "c"))],
            [("a", (0, (4, 4))), ("b", (1, (5, 5))), ("c", (2, (6, 6)))],
            [(0, 0), (1, 1), (2, 2)],
            [("a", (0, 4)), ("b", (1, 5)), ("c", (2, 6))],
        ]
        for _ in range(ROUNDS):
            self.assertEqual(comprehensions(), expected)

    def test_what_is_left_in_the_sources(self):
        # The first source's item is taken before the second is found to
        # have ended, and the other way round it isn't.
        for _ in range(ROUNDS):
            first, second = iter(range(5)), enumerate("ab")
            self.assertEqual([p for p, q in zip(first, second)], [0, 1])
            self.assertEqual(list(first), [3, 4])
            first, second = iter(range(2)), enumerate("abcd")
            self.assertEqual([q for p, q in zip(first, second)],
                             [(0, "a"), (1, "b")])
            self.assertEqual(list(second), [(2, "c"), (3, "d")])
            shared = enumerate("abcd")
            self.assertEqual([(p, q) for p, q in zip(shared, shared)],
                             [((0, "a"), (1, "b")), ((2, "c"), (3, "d"))])

    def test_sources_that_change(self):
        for _ in range(ROUNDS):
            items = [1, 2, 3]
            seen = []
            for p, (i, item) in zip(range(10), enumerate(items)):
                seen.append((p, i, item))
                if item == 2:
                    items.append(4)
            self.assertEqual(
                seen, [(0, 0, 1), (1, 1, 2), (2, 2, 3), (3, 3, 4)])
            names = {"a": 1, "b": 2}
            with self.assertRaises(RuntimeError):
                for p, (i, name) in zip(range(10), enumerate(names)):
                    names[name * 2] = 0


if __name__ == "__main__":
    unittest.main()
