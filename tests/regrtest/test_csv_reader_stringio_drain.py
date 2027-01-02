"""`list(csv.reader(io.StringIO(text)))` and other drains of a reader
over an in-memory stream: every record, `line_num`, the stream's state
at the end, records spanning lines, empty input, and a reader stepped
past its end."""

import csv
import io
import unittest

N = 300


class CsvStringIODrainTest(unittest.TestCase):
    def test_list_drain(self):
        text = "a,b,c\n1,2,3\n4,5,6\n"
        for _ in range(N):
            f = io.StringIO(text)
            r = csv.reader(f)
            self.assertEqual(list(r), [["a", "b", "c"], ["1", "2", "3"], ["4", "5", "6"]])
            self.assertEqual(r.line_num, 3)
            self.assertEqual(f.tell(), len(text))
            self.assertEqual(f.read(), "")
            with self.assertRaises(StopIteration):
                next(r)

    def test_no_final_newline_and_crlf(self):
        for _ in range(N):
            self.assertEqual(list(csv.reader(io.StringIO("x,y\r\nz,w"))), [["x", "y"], ["z", "w"]])
            self.assertEqual(list(csv.reader(io.StringIO("only"))), [["only"]])

    def test_empty(self):
        for _ in range(N):
            r = csv.reader(io.StringIO(""))
            self.assertEqual(list(r), [])
            self.assertEqual(r.line_num, 0)

    def test_quoted_and_multiline(self):
        text = 'a,"b,c",d\n"x\ny",z\n"q""r",s\n'
        want = [["a", "b,c", "d"], ["x\ny", "z"], ['q"r', "s"]]
        for _ in range(N):
            r = csv.reader(io.StringIO(text))
            self.assertEqual(list(r), want)
            self.assertEqual(r.line_num, 4)

    def test_partial_then_drain(self):
        text = "1\n2\n3\n4\n"
        for _ in range(N):
            f = io.StringIO(text)
            r = csv.reader(f)
            self.assertEqual(next(r), ["1"])
            self.assertEqual(list(r), [["2"], ["3"], ["4"]])
            self.assertEqual(r.line_num, 4)

    def test_sorted_and_tuple_drains(self):
        for _ in range(N):
            self.assertEqual(sorted(csv.reader(io.StringIO("b\na\nc\n"))), [["a"], ["b"], ["c"]])
            self.assertEqual(tuple(csv.reader(io.StringIO("1,2\n"))), (["1", "2"],))

    def test_dialect_and_quoting(self):
        for _ in range(N // 3):
            r = csv.reader(io.StringIO("a;b\n'c;d';e\n"), delimiter=";", quotechar="'")
            self.assertEqual(list(r), [["a", "b"], ["c;d", "e"]])
            r = csv.reader(io.StringIO('1,"x"\n'), quoting=csv.QUOTE_NONNUMERIC)
            self.assertEqual(list(r), [[1.0, "x"]])

    def test_strict_error(self):
        for _ in range(N // 3):
            with self.assertRaises(csv.Error):
                list(csv.reader(io.StringIO('a,"b\n'), strict=True))

    def test_closed_stream(self):
        f = io.StringIO("a\nb\n")
        r = csv.reader(f)
        self.assertEqual(next(r), ["a"])
        f.close()
        with self.assertRaises(ValueError):
            list(r)


if __name__ == "__main__":
    unittest.main()
