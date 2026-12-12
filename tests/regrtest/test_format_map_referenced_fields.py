"""`str.format_map` over a dict whose unreferenced values aren't plain
scalars (a list beside the fields), from a compiled loop: the fields
read, escapes, conversions and specs, and the shapes the full call
takes (trailers, a nested spec field, a missing key, a positional
field, a referenced container, a dict subclass with `__missing__`)."""

import unittest

N = 3000
D = {"a": 1, "b": [1, 2], "c": "x", "w": 5, "f": 2.5, "n": None}


def run(template, mapping=D):
    out = None
    for i in range(N):
        out = template.format_map(mapping)
    return out


class Missing(dict):
    def __missing__(self, key):
        return key.upper()


class FormatMapFields(unittest.TestCase):
    def test_plain_fields(self):
        self.assertEqual(run("{a}-{c}"), "1-x")
        self.assertEqual(run("{{a}} {a}"), "{a} 1")
        self.assertEqual(run("{c!r}:{a:>3}:{f:.2f}:{n}"), "'x':  1:2.50:None")
        self.assertEqual(run("no fields"), "no fields")
        self.assertEqual(run("café {c}"), "café x")

    def test_general_shapes(self):
        self.assertEqual(run("{b}"), "[1, 2]")
        self.assertEqual(run("{b[0]}"), "1")
        self.assertEqual(run("{a.real}"), "1")
        self.assertEqual(run("{a:{w}}"), "    1")
        self.assertEqual(run("{c} {k}", Missing(c="x")), "x K")
        with self.assertRaises(KeyError):
            run("{zz}")
        with self.assertRaises(ValueError):
            run("{0}")
        with self.assertRaises(ValueError):
            run("{a")
        with self.assertRaises(ValueError):
            run("a}")


if __name__ == "__main__":
    unittest.main()
