"""`str % big_int`, alone or in a tuple, in code that runs often enough to
be compiled (a lambda called in a loop, a function's loop), renders as
it does the first time, for every conversion an int takes, and raises
the same errors: `%c` of an int past the code point range, a mapping
template given an int, too few or too many arguments."""
import unittest

BIG = [2**64, 2**64 + 1, -(2**64), 2**100 + 12345, 2**128 - 1, 3**90,
       -(3**90), 10**30]
CONVERSIONS = ["%d", "%i", "%u", "%s", "%r", "%x", "%X", "%o", "%#x",
               "%#o", "%40d", "%-40d|", "%+d", "% d", "%040x", "%e",
               "%.3g", "%f"]

EXPECTED_FIRST = {
    "%d": "18446744073709551616",
    "%x": "10000000000000000",
    "%o": "2000000000000000000000",
    "%e": "1.844674e+19",
}


def render(t, v):
    return t % v


def render_pair(t, v):
    return t % (v, v)


class BigIntPercentTest(unittest.TestCase):
    def test_conversions_stay_stable(self):
        first = {}
        for t in CONVERSIONS:
            for v in BIG:
                first[t, v] = render(t, v)
        for t, s in EXPECTED_FIRST.items():
            self.assertEqual(first[t, BIG[0]], s)
        for rounds in range(400):
            for t in CONVERSIONS:
                v = BIG[rounds % len(BIG)]
                self.assertEqual(render(t, v), first[t, v])
                f = lambda: t % v
                self.assertEqual(f(), first[t, v])

    def test_tuple_of_big_and_small(self):
        for rounds in range(400):
            v = BIG[rounds % len(BIG)]
            self.assertEqual(render_pair("%d-%x", v),
                             "%s-%s" % (str(v), format(v, "x")))
            self.assertEqual("%s:%d:%s" % ("a", v, None),
                             "a:" + str(v) + ":None")
            self.assertEqual("%032x" % (2**127 + rounds),
                             format(2**127 + rounds, "032x"))

    def test_errors(self):
        for rounds in range(300):
            with self.assertRaises(OverflowError):
                "%c" % (2**64 + rounds)
            with self.assertRaises(TypeError):
                "%(a)s" % (2**64 + rounds)
            with self.assertRaises(TypeError):
                "%d %d" % (2**64 + rounds)
            with self.assertRaises(TypeError):
                "%d" % (2**64, rounds)


if __name__ == "__main__":
    unittest.main()
