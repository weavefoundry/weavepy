"""Builtin method calls on lists, dicts, sets and strs whose sites first run
after the code was compiled (a later loop of a function an earlier loop
made hot): each call takes the receiver's own method, also when one site
sees several kinds of receiver, a subclass, or a value of another type."""
import unittest


class D(dict):
    def get(self, k, default=None):
        return ("sub", k)


class L(list):
    def copy(self):
        return "sub-copy"


def late_sites(n, items):
    d = {}
    for i in range(n):
        d[i & 63] = i
        d["k%d" % (i & 15)] = i
    total = 0
    out = []
    for i in range(n):
        v = d.get("k%d" % (i & 15))
        if v is not None:
            total += v
        out.append(d.get(i & 63, -1))
    seen = set()
    for i in range(n):
        seen.add(i % 7)
    words = []
    for i in range(n):
        words.append(("Ab%d" % (i & 3)).upper())
    copies = []
    for x in items:
        copies.append(x.copy())
    gets = []
    for x in items:
        if hasattr(x, "get"):
            gets.append(x.get("k1", "none"))
    return total, sum(out), sorted(seen), words[-4:], copies, gets


class LateSites(unittest.TestCase):
    def test_late_sites(self):
        items = [{"k1": 1}, [1, 2], {3}, D(k1=5), L([4]), {"k1": 2}, [5]]
        for n in (10, 300, 3000):
            total, s, seen, words, copies, gets = late_sites(n, items)
            d = {}
            for i in range(n):
                d[i & 63] = i
                d["k%d" % (i & 15)] = i
            self.assertEqual(total, sum(d["k%d" % (i & 15)] for i in range(n)))
            self.assertEqual(s, sum(d.get(i & 63, -1) for i in range(n)))
            self.assertEqual(seen, sorted({i % 7 for i in range(n)}))
            self.assertEqual(words, ["AB%d" % ((n - 4 + j) & 3) for j in range(4)])
            self.assertEqual(
                copies, [{"k1": 1}, [1, 2], {3}, {"k1": 5}, "sub-copy", {"k1": 2}, [5]]
            )
            self.assertEqual(gets, [1, ("sub", "k1"), 2])

    def test_kind_changes_at_a_site(self):
        def run(xs):
            out = []
            for x in xs:
                out.append(x.copy())
            return out

        base = [[1], {"a": 1}, {2}, [3], {"b": 2}]
        for _ in range(2000):
            run([[0]])
        got = run(base * 3)
        self.assertEqual(got, [x.copy() for x in base * 3])
        self.assertEqual([type(x) for x in got], [type(x) for x in base * 3])

    def test_str_methods_late(self):
        def run(n):
            acc = 0
            for i in range(n):
                acc += i
            parts = []
            for i in range(n):
                parts.append("a,b".split(","))
            return acc, parts[-1], len(parts)

        for n in (5, 5000):
            self.assertEqual(run(n), (n * (n - 1) // 2, ["a", "b"], n))


if __name__ == "__main__":
    unittest.main()
