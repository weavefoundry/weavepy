"""csv.reader(f, name) of a registered dialect, as DictReader calls it.

The reader takes the registered dialect itself and remembers its packed
view; a name registered again, unregistered, or never registered must
read as CPython reads it.
"""

import csv
import io
import unittest

TEXT = "a;b,c\n1;2,3\n"


class CsvNamedDialectsTest(unittest.TestCase):
    def tearDown(self):
        for name in ("semi", "pipe"):
            try:
                csv.unregister_dialect(name)
            except csv.Error:
                pass

    def test_excel(self):
        for _ in range(2000):
            rows = list(csv.reader(io.StringIO(TEXT), "excel"))
        self.assertEqual(rows, [["a;b", "c"], ["1;2", "3"]])
        r = csv.reader(io.StringIO(TEXT), "excel")
        self.assertIs(r.dialect, csv.get_dialect("excel"))
        for _ in range(500):
            d = list(csv.DictReader(io.StringIO("x,y\n1,2\n")))
        self.assertEqual(d, [{"x": "1", "y": "2"}])

    def test_reregistered(self):
        csv.register_dialect("semi", delimiter=";")
        for _ in range(300):
            rows = list(csv.reader(io.StringIO(TEXT), "semi"))
        self.assertEqual(rows, [["a", "b,c"], ["1", "2,3"]])
        csv.register_dialect("semi", delimiter=",")
        self.assertEqual(list(csv.reader(io.StringIO(TEXT), "semi")),
                         [["a;b", "c"], ["1;2", "3"]])
        csv.register_dialect("pipe", delimiter="|", quotechar="'")
        self.assertEqual(list(csv.reader(["'a|b'|c"], "pipe")),
                         [["a|b", "c"]])
        self.assertEqual(list(csv.reader(io.StringIO(TEXT), "semi")),
                         [["a;b", "c"], ["1;2", "3"]])

    def test_unknown_and_removed(self):
        with self.assertRaises(csv.Error):
            csv.reader([], "no-such-dialect")
        csv.register_dialect("semi", delimiter=";")
        list(csv.reader(["a;b"], "semi"))
        csv.unregister_dialect("semi")
        with self.assertRaises(csv.Error):
            csv.reader([], "semi")

    def test_name_with_overrides(self):
        for _ in range(300):
            rows = list(csv.reader(io.StringIO(TEXT), "excel", delimiter=";"))
        self.assertEqual(rows, [["a", "b,c"], ["1", "2,3"]])
        self.assertEqual(list(csv.reader(io.StringIO(TEXT), "excel")),
                         [["a;b", "c"], ["1;2", "3"]])
        self.assertEqual(list(csv.reader(["a\tb"], "excel-tab")),
                         [["a", "b"]])


if __name__ == "__main__":
    unittest.main()
