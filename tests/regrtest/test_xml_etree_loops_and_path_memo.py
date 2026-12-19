"""`for child in elem`, `elem.iter()` and `elem.itertext()` loops step
their native iterator from compiled code and end without a
`StopIteration`; `find`, `findall` and `findtext` keep the steps of the
paths they last ran. Each matches the Python `Element`: mutation during
a loop, shared iterators, subclasses, shadowed methods, and changes to
`ElementPath` and its cache."""

import unittest
import xml.etree.ElementPath as ElementPath
import xml.etree.ElementTree as ET

N = 300

# CPython's C `Element` keeps its fields in a struct (no instance
# attributes), walks subclass children itself, and runs plain tag paths
# without `ElementPath`; the checks of those behaviors are for the Python
# `Element`, which WeavePy's natives must match.
C_ELEMENT = not hasattr(ET.Element("probe"), "__dict__")
python_element = unittest.skipIf(C_ELEMENT, "the Python Element's behavior")

XML = (
    "<root>"
    + "".join(
        '<item id="%d" kind="%s"><name>n%d</name><v>%d</v>tail%d</item>'
        % (i, "ab"[i % 2], i, i, i)
        for i in range(6)
    )
    + "</root>"
)


def tree():
    return ET.fromstring(XML)


class ElementLoops(unittest.TestCase):
    def test_children_loop(self):
        root = tree()
        for _ in range(N):
            ids = []
            for child in root:
                ids.append(child.get("id"))
        self.assertEqual(ids, ["0", "1", "2", "3", "4", "5"])

    def test_empty_element_loop(self):
        leaf = ET.Element("leaf")
        for _ in range(N):
            for child in leaf:
                self.fail("no children")

    def test_children_appended_during_the_loop(self):
        for _ in range(N):
            root = ET.Element("r")
            ET.SubElement(root, "a")
            seen = []
            for child in root:
                seen.append(child.tag)
                if len(root) < 4:
                    ET.SubElement(root, "x%d" % len(root))
        self.assertEqual(seen, ["a", "x1", "x2", "x3"])

    def test_children_removed_during_the_loop(self):
        for _ in range(N):
            root = tree()
            seen = []
            for child in root:
                seen.append(child.get("id"))
                if child.get("id") == "1":
                    del root[3:]
        self.assertEqual(seen, ["0", "1", "2"])

    def test_clear_during_the_loop(self):
        for _ in range(N):
            root = tree()
            seen = []
            for child in root:
                seen.append(child.get("id"))
                root.clear()
        self.assertEqual(seen, ["0"])

    def test_shared_iterator_stays_exhausted(self):
        for _ in range(N):
            root = tree()
            it = iter(root)
            count = 0
            for _child in it:
                count += 1
            ET.SubElement(root, "late")
            self.assertEqual(list(it), [])
            with self.assertRaises(StopIteration):
                next(it)
        self.assertEqual(count, 6)

    def test_break_and_resume(self):
        root = tree()
        for _ in range(N):
            it = iter(root)
            for child in it:
                if child.get("id") == "2":
                    break
            rest = [c.get("id") for c in it]
        self.assertEqual(rest, ["3", "4", "5"])

    def test_nested_loops(self):
        root = tree()
        for _ in range(N):
            got = []
            for item in root:
                for part in item:
                    got.append(part.tag)
        self.assertEqual(got, ["name", "v"] * 6)

    def test_iter_walk(self):
        root = tree()
        for _ in range(N):
            tags = []
            for e in root.iter():
                tags.append(e.tag)
            names = []
            for e in root.iter("name"):
                names.append(e.text)
        self.assertEqual(tags, ["root"] + ["item", "name", "v"] * 6)
        self.assertEqual(names, ["n%d" % i for i in range(6)])

    def test_iter_walk_sees_mutation(self):
        for _ in range(50):
            root = tree()
            seen = []
            for e in root.iter("item"):
                seen.append(e.get("id"))
                if e.get("id") == "2":
                    root.remove(root[5])
        self.assertEqual(seen, ["0", "1", "2", "3", "4"])

    def test_itertext(self):
        root = tree()
        for _ in range(N):
            parts = []
            for t in root.itertext():
                parts.append(t)
        self.assertEqual("".join(parts), "".join("n%d%dtail%d" % (i, i, i) for i in range(6)))

    def test_subclass_elements(self):
        class Loud(ET.Element):
            def __getitem__(self, index):
                return "loud%d" % index if index < 2 else super().__getitem__(index + 100)

        loud = Loud("r")
        for _ in range(N):
            got = []
            for x in loud:
                got.append(x)
        self.assertEqual(got, ["loud0", "loud1"])

    @python_element
    def test_subclass_children_inside_a_walk(self):
        class Quiet(ET.Element):
            def iter(self, tag=None):
                yield "from-subclass"

        root = ET.Element("r")
        ET.SubElement(root, "a")
        root.append(Quiet("q"))
        ET.SubElement(root, "b")
        for _ in range(N):
            got = []
            for e in root.iter():
                got.append(e if isinstance(e, str) else e.tag)
        self.assertEqual(got, ["r", "a", "from-subclass", "b"])

    @python_element
    def test_instance_attribute_on_an_element(self):
        root = tree()
        root[1].extra = "x"
        for _ in range(N):
            got = []
            for e in root.iter("item"):
                got.append(e.get("id"))
            ids = [c.get("id") for c in root]
        self.assertEqual(got, ["0", "1", "2", "3", "4", "5"])
        self.assertEqual(ids, got)

    @python_element
    def test_non_list_children(self):
        root = ET.Element("r")
        root._children = (ET.Element("a"), ET.Element("b"))
        for _ in range(N):
            got = []
            for child in root:
                got.append(child.tag)
        self.assertEqual(got, ["a", "b"])

    def test_loop_variable_keeps_elements_alive(self):
        import weakref

        for _ in range(50):
            root = tree()
            refs = []
            for child in root:
                refs.append(weakref.ref(child))
            del root, child
            import gc

            gc.collect()
            self.assertEqual(sum(r() is not None for r in refs), 0)


class PathMemo(unittest.TestCase):
    def test_find_family(self):
        root = tree()
        for _ in range(N):
            item = root.find("item")
            name = root[2].find("name")
            text = root[3].findtext("v")
            missing = (root.find("nope"), root.findtext("nope"), root.findtext("nope", "dflt"))
            many = root.findall("item")
        self.assertEqual(item.get("id"), "0")
        self.assertEqual(name.text, "n2")
        self.assertEqual(text, "3")
        self.assertEqual(missing, (None, None, "dflt"))
        self.assertEqual(len(many), 6)

    def test_paths_alternate_at_one_site(self):
        root = tree()
        paths = ["item", "./item/name", ".//v", "item[@kind='a']", "item[@id]", "*", "."]
        want = [6, 6, 6, 3, 6, 6, 1]
        for _ in range(N):
            got = [len(root.findall(p)) for p in paths]
        self.assertEqual(got, want)

    def test_equal_paths_of_distinct_strings(self):
        root = tree()
        for i in range(N):
            path = "".join(["it", "em"])
            self.assertEqual(len(root.findall(path)), 6)
            self.assertEqual(root.find("".join(["./item[@id='", str(i % 6), "']"])).get("id"), str(i % 6))

    def test_cache_cleared(self):
        root = tree()
        for _ in range(N):
            self.assertEqual(len(root.findall("item")), 6)
            ElementPath._cache.clear()
        self.assertEqual(len(root.findall("item")), 6)

    @python_element
    def test_cache_entry_replaced(self):
        root = tree()
        for _ in range(20):
            self.assertEqual(len(root.findall("item")), 6)
            self.assertEqual(len(root.findall("./item/name")), 6)
        key = ("item",)
        saved = ElementPath._cache[key]
        try:
            ElementPath._cache[key] = ElementPath._cache[("./item/name",)]
            got = root.findall("item")
            self.assertEqual([e.tag for e in got], ["name"] * 6)
        finally:
            ElementPath._cache[key] = saved
        self.assertEqual([e.tag for e in root.findall("item")], ["item"] * 6)

    @python_element
    def test_cache_rebound(self):
        root = tree()
        for _ in range(20):
            self.assertEqual(len(root.findall("item")), 6)
        saved = ElementPath._cache
        try:
            ElementPath._cache = {}
            for _ in range(20):
                self.assertEqual(len(root.findall("item")), 6)
            self.assertIn(("item",), ElementPath._cache)
        finally:
            ElementPath._cache = saved

    @python_element
    def test_path_function_replaced(self):
        root = tree()
        for _ in range(20):
            self.assertEqual(root.find("item").get("id"), "0")
        saved = ElementPath.find
        try:
            ElementPath.find = lambda elem, path, namespaces=None: "patched"
            for _ in range(20):
                self.assertEqual(root.find("item"), "patched")
        finally:
            ElementPath.find = saved
        for _ in range(20):
            self.assertEqual(root.find("item").get("id"), "0")

    def test_namespaces_argument(self):
        root = ET.fromstring('<r xmlns:p="urn:x"><p:a/><p:a/><b/></r>')
        ns = {"p": "urn:x"}
        for _ in range(N):
            got = (len(root.findall("p:a", ns)), len(root.findall("b")), root.find("p:a", namespaces=ns).tag)
        self.assertEqual(got, (2, 1, "{urn:x}a"))

    def test_tree_changes_are_seen(self):
        root = tree()
        for i in range(N):
            self.assertEqual(len(root.findall("item")), 6 + i)
            ET.SubElement(root, "item")
        root[0].tag = "other"
        self.assertEqual(len(root.findall("item")), 5 + N)
        self.assertEqual(root.find("other").get("id"), "0")

    def test_get_and_set(self):
        root = tree()
        item = root[4]
        for i in range(N):
            self.assertEqual(item.get("id"), "4")
            self.assertIsNone(item.get("zz"))
            self.assertEqual(item.get("zz", 7), 7)
            item.set("n", str(i))
        self.assertEqual(item.get("n"), str(N - 1))
        item.attrib = {"id": "new"}
        self.assertEqual(item.get("id"), "new")

    def test_trailing_slash_path(self):
        root = tree()
        for _ in range(N):
            got = (root.find("item/").tag, len(root.findall("item/")))
        self.assertEqual(got, ("name", 12))


if __name__ == "__main__":
    unittest.main()
