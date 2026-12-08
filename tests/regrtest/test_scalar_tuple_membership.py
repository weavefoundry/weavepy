"""`x in (...)` and `x in [...]` of a str or int against scalar items,
mixed with items equality must still decide, in loops long enough for
every tier (tier 2 included)."""

import unittest

N = 3000


class S(str):
    pass


class Eq:
    def __init__(self, v):
        self.v = v

    def __eq__(self, o):
        return o == self.v

    __hash__ = None


class ScalarTupleMembership(unittest.TestCase):
    def test_str_hits_and_misses(self):
        hits = 0
        for i in range(N):
            s = "abcd"[i % 4] + ("" if i % 3 else "x")
            hits += s in ("a", "b", 1, None, 2.5, b"c")
            hits += s not in ("c", "dx")
        self.assertEqual(
            hits,
            sum(
                (("abcd"[i % 4] + ("" if i % 3 else "x")) in ("a", "b"))
                + (("abcd"[i % 4] + ("" if i % 3 else "x")) not in ("c", "dx"))
                for i in range(N)
            ),
        )

    def test_int_against_bools_floats_and_big_ints(self):
        n = 0
        for i in range(N):
            k = i % 5
            n += k in (True,)          # 1 == True
            n += k in (2.0,)           # 2 == 2.0
            n += k in ("3", None, b"")
            n += (k + 2**70 - 2**70) in (4, 2**70)
        self.assertEqual(n, 3 * (N // 5))

    def test_str_subclass_items_and_needles(self):
        items = ("a", S("b"))
        n = 0
        for i in range(N):
            n += "b" in items
            n += S("a") in items
        self.assertEqual(n, 2 * N)

    def test_custom_eq_items_still_asked(self):
        items = ("x", Eq("y"), 3)
        n = 0
        for _ in range(N):
            n += "y" in items
            n += 7 in (1, Eq(7))
        self.assertEqual(n, 2 * N)

    def test_lists_change_under_the_loop(self):
        lst = ["a", "b"]
        n = 0
        for i in range(N):
            if i == N // 2:
                lst.append("c")
                lst[0] = 5
            n += "c" in lst
            n += "a" in lst
            n += 5 in lst
        self.assertEqual(n, (N - N // 2) * 2 + N // 2)

    def test_hidden_name_idiom(self):
        names = ["a.py", ".git", "b", ".x"] * 10
        k = 0
        for _ in range(N // 10):
            for p in names:
                if p[0] in (".", b"."[0]):
                    k += 1
        self.assertEqual(k, 20 * (N // 10))


if __name__ == "__main__":
    unittest.main()
