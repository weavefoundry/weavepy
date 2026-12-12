"""json.dump to a stream: the text written for values the default encoder
takes, and, when encoding fails partway (an unserializable value, a
circular reference, a non-string key), what the stream holds before the
error, as CPython's chunked writes leave it, in loops long enough for
every tier."""

import io
import json
import unittest

N = 500


class Recorder:
    def __init__(self):
        self.parts = []

    def write(self, s):
        self.parts.append(s)


class JsonDump(unittest.TestCase):
    def test_values(self):
        values = [{}, [], "x", 1, 2.5, None, True, {"a": [1, {"b": None}]},
                  [1, "é", "☃"], {"k": float("inf")}, (1, 2)]
        for _ in range(N):
            for v in values:
                s = io.StringIO()
                json.dump(v, s)
                self.assertEqual(s.getvalue(), json.dumps(v))

    def test_partial_on_unserializable(self):
        for _ in range(N):
            s = io.StringIO()
            with self.assertRaises(TypeError):
                json.dump([1, 2, {"a": object()}], s)
            self.assertEqual(s.getvalue(), '[1, 2, {"a": ')

    def test_partial_on_circular(self):
        a = [1]
        a.append(a)
        for _ in range(N):
            s = io.StringIO()
            with self.assertRaisesRegex(ValueError, "Circular reference"):
                json.dump(a, s)
            self.assertEqual(s.getvalue(), "[1, ")

    def test_partial_on_bad_key(self):
        for _ in range(N):
            s = io.StringIO()
            with self.assertRaises(TypeError):
                json.dump({"a": 1, (1, 2): 2}, s)
            self.assertEqual(s.getvalue(), '{"a": 1')

    def test_options_still_chunked(self):
        for _ in range(N // 10):
            r = Recorder()
            json.dump({"a": [1, 2]}, r, indent=2)
            self.assertGreater(len(r.parts), 1)
            self.assertEqual("".join(r.parts), json.dumps({"a": [1, 2]}, indent=2))
            r = Recorder()
            json.dump([1, object()], r, default=lambda o: "d")
            self.assertEqual("".join(r.parts), '[1, "d"]')

    def test_subclasses(self):
        class D(dict):
            pass

        class L(list):
            pass

        for _ in range(N):
            s = io.StringIO()
            json.dump(D(a=L([1, 2])), s)
            self.assertEqual(s.getvalue(), '{"a": [1, 2]}')


if __name__ == "__main__":
    unittest.main()
