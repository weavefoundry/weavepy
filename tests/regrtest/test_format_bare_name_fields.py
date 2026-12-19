"""`str.format(**m)` and `str.format_map(m)` with bare-name fields: str,
int, big int, float, bool, None and instance values, `str` subclass keys
and values, missing keys, a dict subclass's `__missing__`, keys whose
hash collides, and fields with digits and underscores."""

import unittest

N = 300


class Money:
    def __format__(self, spec):
        return "$" + spec


class S(str):
    pass


class Key:
    def __init__(self, s):
        self.s = s
        self.eqs = 0

    def __hash__(self):
        return hash(self.s)

    def __eq__(self, o):
        self.eqs += 1
        return o == self.s


class Missing(dict):
    def __missing__(self, k):
        return "<" + k + ">"


class BareNameTest(unittest.TestCase):
    def test_values(self):
        row = {"name": "ann", "age": 41, "big": 2**80, "f": 1.5, "b": True,
               "n": None, "m": Money(), "s": S("sub"), "_x1": "u"}
        t = "{name}|{age}|{big}|{f}|{b}|{n}|{m}|{s}|{_x1}"
        want = "ann|41|%d|1.5|True|None|$|sub|u" % 2**80
        for _ in range(N):
            self.assertEqual(t.format(**row), want)
            self.assertEqual(t.format_map(row), want)
            self.assertEqual("{name!r} {age:>4}".format_map(row), "'ann'   41")

    def test_missing_and_subclass(self):
        for _ in range(N):
            with self.assertRaises(KeyError) as cm:
                "{nope}".format_map({"a": 1})
            self.assertEqual(cm.exception.args, ("nope",))
            with self.assertRaises(KeyError):
                "{a} {nope}".format(a=1)
            self.assertEqual("{a}-{zz}".format_map(Missing(a=1)), "1-<zz>")

    def test_str_subclass_and_exotic_keys(self):
        k = Key("name")
        d = {k: "via-eq"}
        for _ in range(N):
            self.assertEqual("{x}".format_map({S("x"): 5}), "5")
            self.assertEqual("{name}".format_map(d), "via-eq")
        self.assertGreater(k.eqs, 0)

    def test_positional_in_format_map(self):
        with self.assertRaises(ValueError):
            "{0}".format_map({"0": 1})
        with self.assertRaises(ValueError):
            "{}".format_map({"": 1})


if __name__ == "__main__":
    unittest.main()
