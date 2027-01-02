"""Events of a parse, element iteration, and runs written to a view."""

import array
import gc
import io
import re
import unittest
import weakref
import xml.etree.ElementTree as ET

DOC = "<r a='1'><x>t<y/>u</x><!-- c --><?p i?><x b='2'/>v</r>"


def told(events):
    return [(name, e if isinstance(e, (str, tuple)) or e is None
             else (e.tag, e.text, e.tail, len(e), dict(e.attrib)))
            for name, e in events]


class ParseEvents(unittest.TestCase):
    def test_start_and_end(self):
        got = [(name, e.tag) for name, e in
               ET.iterparse(io.StringIO(DOC), ("start", "end"))]
        self.assertEqual(got, [
            ("start", "r"), ("start", "x"), ("start", "y"), ("end", "y"),
            ("end", "x"), ("start", "x"), ("end", "x"), ("end", "r")])

    def test_what_an_element_holds_at_its_event(self):
        parser = ET.XMLPullParser(("start", "end"))
        seen = []
        for part in re.findall("<[^>]*>|[^<]+", DOC):
            parser.feed(part)
            parser.flush()
            seen += told(parser.read_events())
        self.assertEqual(seen, [
            ("start", ("r", None, None, 0, {"a": "1"})),
            ("start", ("x", None, None, 0, {})),
            ("start", ("y", None, None, 0, {})),
            ("end", ("y", None, None, 0, {})),
            ("end", ("x", "t", None, 1, {})),
            ("start", ("x", None, None, 0, {"b": "2"})),
            ("end", ("x", None, None, 0, {"b": "2"})),
            ("end", ("r", None, None, 2, {"a": "1"}))])

    def test_all_kinds(self):
        doc = "<r xmlns:n='u'><!--c--><n:x/><?p i?></r>"
        kinds = ("start", "end", "start-ns", "end-ns", "comment", "pi")
        got = []
        for name, e in ET.iterparse(io.StringIO(doc), kinds):
            got.append((name, e.text if name in ("comment", "pi")
                        else getattr(e, "tag", e)))
        self.assertEqual(got, [
            ("start-ns", ("n", "u")), ("start", "r"), ("comment", "c"),
            ("start", "{u}x"), ("end", "{u}x"), ("pi", "p i"),
            ("end", "r"), ("end-ns", None)])

    def test_error_in_the_middle(self):
        events = ET.iterparse(io.StringIO("<r><x/></y>"))
        self.assertEqual(next(events)[1].tag, "x")
        with self.assertRaises(ET.ParseError):
            next(events)

    def test_elements_dropped_as_they_come(self):
        doc = "<r>" + "<i><v>1</v></i>" * 3000 + "</r>"
        n = 0
        for _, e in ET.iterparse(io.StringIO(doc)):
            if e.tag == "i":
                n += int(e[0].text)
                e.clear()
        self.assertEqual(n, 3000)

    def test_a_target_of_its_own(self):
        class Target(ET.TreeBuilder):
            def start(self, tag, attrs):
                return super().start(tag.upper(), attrs)

            def end(self, tag):
                return super().end(tag.upper())

        parser = ET.XMLParser(target=Target())
        parser.feed("<a><b/></a>")
        self.assertEqual(parser.close().tag, "A")

    def test_parser_freed(self):
        parser = ET.XMLPullParser(("start", "end"))
        parser.feed("<a><b/>")
        ref = weakref.ref(parser)
        del parser
        gc.collect()
        self.assertIsNone(ref())


class Walks(unittest.TestCase):
    def test_iter(self):
        root = ET.XML("<r><a><b/><c><b/></c></a><b/><d/></r>")
        self.assertEqual("".join(e.tag for e in root.iter()), "rabcbbd")
        self.assertEqual(len(list(root.iter("b"))), 3)
        self.assertEqual(len(list(root.iter("r"))), 1)
        self.assertEqual(list(root.iter("z")), [])

    def test_children_added_after_a_yield(self):
        root = ET.XML("<r><a/><b/></r>")
        tags = []
        for e in root.iter():
            tags.append(e.tag)
            if e.tag == "a":
                ET.SubElement(e, "new")
            if e.tag == "b":
                ET.SubElement(root, "last")
        self.assertEqual(tags, ["r", "a", "new", "b", "last"])


class RunsWrittenToAView(unittest.TestCase):
    def test_bytes(self):
        for cast in (None, "B", "b", "c"):
            data = bytearray(b"0123456789")
            view = memoryview(data)
            if cast:
                view = view.cast(cast)
            source = memoryview(b"abc")
            if cast:
                source = source.cast(cast)
            view[2:5] = source
            view[-2:] = view[2:4]
            view[4:4] = source[:0]
            self.assertEqual(data, b"01abc567ab")
            with self.assertRaises(ValueError):
                view[2:5] = source[:2]

    def test_wider_items(self):
        a = array.array("i", range(10))
        view = memoryview(a)
        view[3:6] = array.array("i", [30, 40, 50])
        view[1:7][1:3] = array.array("i", [-2, -3])
        view[::3] = array.array("i", [7] * 4)
        self.assertEqual(a.tolist(), [7, 1, -2, 7, 40, 50, 7, 7, 8, 7])

    def test_overlapping(self):
        data = bytearray(range(10))
        view = memoryview(data)
        view[2:8] = view[0:6]
        self.assertEqual(list(data), [0, 1, 0, 1, 2, 3, 4, 5, 8, 9])
        view[0:6] = view[2:8]
        self.assertEqual(list(data), [0, 1, 2, 3, 4, 5, 4, 5, 8, 9])

    def test_strided(self):
        data = bytearray(10)
        memoryview(data)[::-1][0:3] = b"abc"
        memoryview(data)[::2][1:3] = b"xy"
        self.assertEqual(data, b"\0\0x\0y\0\0cba")

    def test_items_of_a_cast_view(self):
        data = bytearray(b"abcdef")
        view = memoryview(data).cast("b").cast("B")
        view[1] = 65
        view[-1] = 66
        self.assertEqual(data, b"aAcdeB")
        self.assertEqual((view[1], view[-1], view[1:3].tobytes()),
                         (65, 66, b"Ac"))
        with self.assertRaises(IndexError):
            view[6]
        square = memoryview(data).cast("B", (2, 3))
        square[1, 0] = 67
        self.assertEqual(data, b"aAcCeB")
        with self.assertRaises(NotImplementedError):
            square[1]


if __name__ == "__main__":
    unittest.main()
