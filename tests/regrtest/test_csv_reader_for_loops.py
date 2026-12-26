"""`for row in csv.reader(...)` loops that keep and step the reader in place.

Compiled code keeps the reader itself for the loop (its `__iter__`
returns it) and reads each record as its `__next__` would, the end
reported with no `StopIteration`. Each case runs hot and must agree with
CPython: the records and `line_num`, records spanning lines, readers
stepped by hand between loop steps, readers resumed after a `break`,
text streams, and dialects.
"""

import csv
import io
import unittest

N = 400


class CsvReaderForLoopTests(unittest.TestCase):
    def test_records_and_line_num(self):
        lines = ["a,b,c", "1,2,3", '"x, y",z,']

        def run():
            out = None
            for _ in range(N):
                r = csv.reader(lines)
                out = []
                for row in r:
                    out.append((r.line_num, row))
                out.append(r.line_num)
            return out

        self.assertEqual(
            run(),
            [(1, ["a", "b", "c"]), (2, ["1", "2", "3"]), (3, ["x, y", "z", ""]), 3],
        )

    def test_record_spanning_lines(self):
        lines = ['a,"multi', 'line",b', "c,d"]

        def run():
            out = None
            for _ in range(N):
                r = csv.reader(lines)
                out = [(row, r.line_num) for row in r]
            return out

        self.assertEqual(run(), [(["a", "multiline", "b"], 2), (["c", "d"], 3)])

    def test_next_between_steps_and_resume(self):
        lines = ["%d,%d" % (i, i * i) for i in range(6)]

        def run():
            out = None
            for _ in range(N):
                r = csv.reader(lines)
                out = []
                for row in r:
                    out.append(row[0])
                    out.append(next(r)[1])
                    if row[0] == "2":
                        break
                for row in r:
                    out.append(row)
                out.append(next(r, "end"))
            return out

        self.assertEqual(run(), ["0", "1", "2", "9", ["4", "16"], ["5", "25"], "end"])

    def test_text_stream(self):
        text = "h1,h2\r\nv1,v2\r\nv3,v4\r\n"

        def run():
            out = None
            for _ in range(N):
                out = [row for row in csv.reader(io.StringIO(text, newline=""))]
            return out

        self.assertEqual(run(), [["h1", "h2"], ["v1", "v2"], ["v3", "v4"]])

    def test_dialects(self):
        lines = ["a;b;'c;d'", "1;2;3"]

        def run():
            out = None
            for _ in range(N):
                out = list(csv.reader(lines, delimiter=";", quotechar="'"))
                out += [row for row in csv.reader(["1,2"], quoting=csv.QUOTE_NONNUMERIC)]
            return out

        self.assertEqual(run(), [["a", "b", "c;d"], ["1", "2", "3"], [1.0, 2.0]])

    def test_errors_inside_loop(self):
        def run():
            caught = 0
            for _ in range(N):
                try:
                    for row in csv.reader(["ok", 5]):
                        pass
                except csv.Error:
                    caught += 1
            return caught

        self.assertEqual(run(), N)

    def test_dict_reader(self):
        lines = ["k,v", "a,1", "b,2"]

        def run():
            out = None
            for _ in range(N):
                out = [(d["k"], d["v"]) for d in csv.DictReader(lines)]
            return out

        self.assertEqual(run(), [("a", "1"), ("b", "2")])


if __name__ == "__main__":
    unittest.main()
