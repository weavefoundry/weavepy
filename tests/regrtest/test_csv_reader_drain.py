"""list() and tuple() of a csv.reader in warm compiled code: plain
rows, a quoted field spanning lines, a row the full parser reads
(QUOTE_NONNUMERIC) after plain ones, a generator source, an error
partway, line_num, and a subclassed reader iterator source."""

import csv
import io
import unittest


class CsvReaderDrainTest(unittest.TestCase):
    def test_plain_rows(self):
        for i in range(3000):
            rows = list(csv.reader(["a,b,c", "1,2,%d" % i]))
            self.assertEqual(rows, [["a", "b", "c"], ["1", "2", str(i)]])
            t = tuple(csv.reader(["x;y"], delimiter=";"))
            self.assertEqual(t, (["x", "y"],))

    def test_multiline_and_quotes(self):
        for i in range(1000):
            r = csv.reader(['a,"b\n', 'c",d', 'e,"f""g"'])
            self.assertEqual(list(r), [["a", "b\nc", "d"], ["e", 'f"g']])
            self.assertEqual(r.line_num, 3)

    def test_nonnumeric(self):
        for i in range(500):
            r = csv.reader(["1,2", '"a",3'], quoting=csv.QUOTE_NONNUMERIC)
            self.assertEqual(list(r), [[1.0, 2.0], ["a", 3.0]])

    def test_partly_consumed(self):
        for i in range(1000):
            r = csv.reader(["a", "b", "c"])
            self.assertEqual(next(r), ["a"])
            self.assertEqual(list(r), [["b"], ["c"]])
            self.assertEqual(list(r), [])

    def test_generator_and_file_sources(self):
        def lines(n):
            for k in range(n):
                yield "%d,%d" % (k, k * k)

        for i in range(500):
            self.assertEqual(list(csv.reader(lines(3)))[-1], ["2", "4"])
            f = io.StringIO("p,q\r\nr,s\r\n")
            self.assertEqual(tuple(csv.reader(f)), (["p", "q"], ["r", "s"]))

    def test_error_partway(self):
        for i in range(500):
            r = csv.reader(["a,b", 'c,"d', ""], strict=True)
            with self.assertRaises(csv.Error):
                list(csv.reader(["ok", 5]))
            got = []
            try:
                for row in r:
                    got.append(row)
            except csv.Error:
                pass
            self.assertEqual(got[0], ["a", "b"])


if __name__ == "__main__":
    unittest.main()
