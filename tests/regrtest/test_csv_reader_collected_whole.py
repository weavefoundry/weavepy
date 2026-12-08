"""`list()`, `tuple()` and `sorted()` of a `csv.reader`: plain records
mixed with ones only the full parser reads (quotes, embedded line
breaks, a record that raises), the reader's `line_num` afterwards, a
reader partly consumed first, a file source and the quoting modes that
convert fields."""

import csv
import io
import unittest

LINES = ["a,b,c", "1,2,3", '"x,y",z', "4,5,6", "", "7,8"]


class Collected(unittest.TestCase):
    def test_list_matches_for_loop(self):
        for i in range(300):
            got = list(csv.reader(LINES))
        want = []
        for row in csv.reader(LINES):
            want.append(row)
        self.assertEqual(got, want)
        self.assertEqual(got[2], ["x,y", "z"])
        self.assertEqual(got[4], [])

    def test_line_num_and_partial(self):
        r = csv.reader(LINES)
        self.assertEqual(next(r), ["a", "b", "c"])
        rest = list(r)
        self.assertEqual(len(rest), len(LINES) - 1)
        self.assertEqual(r.line_num, len(LINES))
        self.assertEqual(list(r), [])
        r = csv.reader(["1,2", "3,4"])
        self.assertEqual(tuple(r), (["1", "2"], ["3", "4"]))
        self.assertEqual(r.line_num, 2)

    def test_multiline_record(self):
        lines = ["p,q", '"r\n', 's",t', "u,v"]
        self.assertEqual(list(csv.reader(lines)), [["p", "q"], ["r\ns", "t"], ["u", "v"]])

    def test_error_mid_list(self):
        r = csv.reader(["1,2", '"a"b', "3,4"], strict=True)
        with self.assertRaises(csv.Error):
            list(r)
        self.assertEqual(r.line_num, 2)
        self.assertEqual(list(r), [["3", "4"]])

    def test_file_and_sorted(self):
        f = io.StringIO("b,2\na,1\nc,3\n")
        self.assertEqual(sorted(csv.reader(f)), [["a", "1"], ["b", "2"], ["c", "3"]])

    def test_nonnumeric(self):
        rows = list(csv.reader(["1,2.5,'x'"], quoting=csv.QUOTE_NONNUMERIC, quotechar="'"))
        self.assertEqual(rows, [[1.0, 2.5, "x"]])

    def test_tuple_source_and_other_dialect(self):
        rows = list(csv.reader(("a;b", "c;d"), delimiter=";"))
        self.assertEqual(rows, [["a", "b"], ["c", "d"]])
        rows = list(csv.reader(iter(["a b", "c d"]), delimiter=" "))
        self.assertEqual(rows, [["a", "b"], ["c", "d"]])


if __name__ == "__main__":
    unittest.main()
