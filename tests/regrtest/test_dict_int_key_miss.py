"""Compiled `d[i]` of an exact dict missing an int key raises its
`KeyError` in compiled code and the frame's own handler catches it; the
exception (its args the key itself), keys of other kinds, a handler that
doesn't match, a miss caught past the frame, dict subclasses with
`__missing__`, and lists, tuples and strings indexed out of range match the
general subscript."""

import unittest


class Missing(dict):
    def __missing__(self, k):
        return -k


class DictIntKeyMiss(unittest.TestCase):
    def test_caught_here(self):
        d = {i: i for i in range(0, 100, 2)}
        hits = misses = 0
        for i in range(3000):
            try:
                hits += d[i % 100] >= 0
            except KeyError as e:
                self.assertEqual(e.args, (i % 100,))
                misses += 1
        self.assertEqual((hits, misses), (1500, 1500))

    def test_other_keys_and_unmatched(self):
        d = {}
        n = 0
        for i in range(1000):
            for k in (i, -i, 2**70 + i, "s%d" % i, (i,), 1.5):
                try:
                    d[k]
                except KeyError as e:
                    self.assertEqual(e.args[0], k)
                    n += 1
        self.assertEqual(n, 6000)

        def inner(i):
            try:
                return d[i]
            except IndexError:
                return "index"

        for i in range(500):
            with self.assertRaises(KeyError):
                inner(i)

    def test_past_the_frame(self):
        d = {}

        def get(i):
            return d[i]

        n = 0
        for i in range(1000):
            try:
                get(i)
            except LookupError:
                n += 1
        self.assertEqual(n, 1000)

    def test_missing_and_sequences(self):
        m = Missing(a=1)
        xs, t, s = [1, 2], (1, 2), "ab"
        out = []
        for i in range(1000):
            out.append(m[i])
            for seq in (xs, t, s):
                try:
                    seq[i + 2]
                except IndexError as e:
                    out.append(str(e))
        self.assertEqual(out[:4], [0, "list index out of range",
                                   "tuple index out of range",
                                   "string index out of range"])
        self.assertEqual(len(out), 4000)


if __name__ == "__main__":
    unittest.main()
