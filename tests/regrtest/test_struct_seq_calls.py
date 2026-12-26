"""Struct sequences built from a tuple or list, in compiled code too.

`os.terminal_size(seq)` and `time.struct_time(seq)` run often enough for
every tier to build them in place; each result, and each refusal, must
match the full constructor's.
"""

import os
import time
import unittest

N = 300


class StructSeqCalls(unittest.TestCase):
    def test_terminal_size(self):
        for n in range(N):
            t = os.terminal_size((n, 24))
            self.assertIs(type(t), os.terminal_size)
            self.assertEqual((t.columns, t.lines), (n, 24))
            self.assertEqual(t, (n, 24))
            self.assertEqual(len(t), 2)
            u = os.terminal_size([80, n])
            self.assertEqual(tuple(u), (80, n))

    def test_struct_time_hidden_fields(self):
        base = (2024, 1, 2, 3, 4, 5, 1, 2, 0)
        for n in range(N):
            t = time.struct_time(base)
            self.assertEqual(t.tm_year, 2024)
            self.assertIsNone(t.tm_zone)
            self.assertIsNone(t.tm_gmtoff)
            u = time.struct_time(base + ("UTC", n))
            self.assertEqual(u.tm_zone, "UTC")
            self.assertEqual(u.tm_gmtoff, n)
            self.assertEqual(len(u), 9)

    def test_other_values(self):
        for n in range(N):
            t = os.terminal_size(([n], "x"))
            self.assertEqual(t.columns, [n])
            self.assertEqual(t.lines, "x")

    def test_bad_lengths(self):
        for n in range(N):
            with self.assertRaises(TypeError):
                os.terminal_size((n,))
            with self.assertRaises(TypeError):
                os.terminal_size((n, 1, 2))


if __name__ == "__main__":
    unittest.main()
