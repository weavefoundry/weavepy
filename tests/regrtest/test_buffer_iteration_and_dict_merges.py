"""Warm code over a `bytearray`'s or `memoryview`'s iterator (`next()`,
`zip`, comprehensions, a buffer changed during iteration), a dict's `|=`
from a dict, `dict.fromkeys` of a dict, `set.union` with dicts, the
`ChainMap` operations built on them, `list()` and `sorted()` of an
`xml.etree` element, and instance iterators of several classes taking
turns."""
import collections
import csv
import io
import unittest
import xml.etree.ElementTree as ET

ROUNDS = 2000


def warm(check, *args):
    """`check`'s answers over a warm loop, which must all agree."""
    seen = None
    for _ in range(ROUNDS):
        got = check(*args)
        if seen is None:
            seen = got
        else:
            assert got == seen, (got, seen)
    return seen


class Key:
    """A key compared by a Python `__eq__`, its hash shared by three."""
    def __init__(self, n):
        self.n = n

    def __hash__(self):
        return self.n % 3

    def __eq__(self, other):
        return isinstance(other, Key) and other.n == self.n

    def __repr__(self):
        return f"Key({self.n})"


class Buffers(unittest.TestCase):
    def test_next_and_zip(self):
        def go(buf):
            it = iter(buf)
            first = [next(it), next(it)]
            return first, list(zip(it, "abc")), next(it, None), list(it)
        for buf in (bytearray(b"\x01\x02\x03\xff\x00\x07"),
                    memoryview(b"\x01\x02\x03\xff\x00\x07")):
            with self.subTest(type(buf).__name__):
                self.assertEqual(warm(go, buf),
                                 ([1, 2], [(3, "a"), (255, "b"), (0, "c")],
                                  None, []))

    def test_comprehensions(self):
        def go(buf):
            return [x * 2 for x in buf], {x for x in buf}, sum(x for x in buf)
        for buf in (bytearray(b"abca"), memoryview(b"abca"),
                    memoryview(bytearray(b"abca")), memoryview(b"xabcay")[1:5]):
            with self.subTest(buf):
                self.assertEqual(warm(go, buf),
                                 ([194, 196, 198, 194], {97, 98, 99}, 391))

    def test_bytearray_changed_while_iterating(self):
        def go():
            b = bytearray(b"\x01\x02\x03\x04")
            out = []
            for i, x in zip(range(100), b):
                out.append(x)
                if i == 0:
                    b[2] = 9
                if i == 1:
                    b.append(5)
                if i == 3:
                    del b[:]
            return out, list(b)
        self.assertEqual(warm(go), ([1, 2, 9, 4], []))

    def test_next_past_the_end_stays_ended(self):
        def go():
            b = bytearray(b"\x01")
            it = iter(b)
            got = [next(it), next(it, "end")]
            b.append(2)
            got.append(next(it, "still"))
            return got
        self.assertEqual(warm(go), [1, "end", "still"])

    def test_memoryview_of_other_formats(self):
        import array
        def go(mv):
            return [x for x in mv]
        self.assertEqual(warm(go, memoryview(array.array("i", [5, -6]))),
                         [5, -6])
        self.assertEqual(warm(go, memoryview(array.array("d", [0.5]))),
                         [0.5])


class DictOrEquals(unittest.TestCase):
    def test_merge_in_place(self):
        def go(src):
            d = {1: "a", "k": "b"}
            same = d
            d |= src
            return d is same, d
        self.assertEqual(warm(go, {2: "c", "k": "z", 1.0: "f"}),
                         (True, {1: "f", "k": "z", 2: "c"}))
        self.assertEqual(warm(go, {}), (True, {1: "a", "k": "b"}))

    def test_merge_from_itself_and_into_empty(self):
        def go():
            d = {1: 2}
            d |= d
            e = {}
            e |= d
            e[3] = 4
            return d, e
        self.assertEqual(warm(go), ({1: 2}, {1: 2, 3: 4}))

    def test_python_eq_keys(self):
        def go():
            d = {Key(0): 0, Key(1): 1}
            d |= {Key(3): 3, Key(0): "new", Key(4): 4}
            return sorted((k.n, v) for k, v in d.items())
        self.assertEqual(warm(go),
                         [(0, "new"), (1, 1), (3, 3), (4, 4)])

    def test_live_iterator_sees_growth(self):
        def go():
            d = {1: 1}
            it = iter(d)
            next(it)
            d |= {2: 2}
            try:
                next(it)
            except RuntimeError as e:
                return str(e)
        self.assertEqual(warm(go), "dictionary changed size during iteration")

    def test_other_operands(self):
        def go(other):
            d = {1: 1}
            try:
                d |= other
            except TypeError as e:
                return str(e)
            return d
        self.assertEqual(warm(go, [(2, 2)]), {1: 1, 2: 2})
        self.assertEqual(warm(go, collections.OrderedDict(a=1)), {1: 1, "a": 1})


class FromKeysAndUnion(unittest.TestCase):
    def test_fromkeys_of_a_dict(self):
        def go(src, *value):
            r = dict.fromkeys(src, *value)
            return list(r.items())
        src = {Key(1): 0, "a": 1, 3: 2, (1, 2): 3}
        del src["a"]
        src["b"] = 4
        self.assertEqual(warm(go, src),
                         [(k, None) for k in src])
        got = warm(go, src, [])
        self.assertTrue(all(v is got[0][1] for _, v in got))
        big = dict.fromkeys(range(500), 1)
        self.assertEqual(warm(lambda: dict.fromkeys(big)),
                         dict.fromkeys(range(500)))

    def test_fromkeys_result_is_independent(self):
        def go():
            src = {1: 1, 2: 2}
            r = dict.fromkeys(src)
            r[3] = None
            del r[1]
            return src, r
        self.assertEqual(warm(go), ({1: 1, 2: 2}, {2: None, 3: None}))

    def test_fromkeys_of_a_dict_subclass_target(self):
        class D(dict):
            pass
        r = warm(lambda: D.fromkeys({1: 1, 2: 2}, 0))
        self.assertEqual((type(r), r), (D, {1: 0, 2: 0}))

    def test_union_with_dicts(self):
        def go(*others):
            r = {9}.union(*others)
            return sorted(r, key=repr), type(r)
        a = {1: 1, 2: 2, "x": 3}
        del a["x"]
        b = {2: 0, 3.0: 1, 1.0: 2}
        self.assertEqual(warm(go, a), ([1, 2, 9], set))
        self.assertEqual(warm(go, a, b), ([1, 2, 3.0, 9], set))
        self.assertEqual(warm(go, a, {Key(1): 0, Key(4): 0}, [7]),
                         ([1, 2, 7, 9, Key(1), Key(4)], set))
        self.assertEqual(warm(lambda: frozenset().union({1: 1})),
                         frozenset({1}))

    def test_chainmap(self):
        def go():
            c = collections.ChainMap({1: "a", 2: "b"}, {2: "c", 4: "d"}, {})
            return list(c), len(c), dict(c), [k for k in c], 4 in c
        self.assertEqual(warm(go),
                         ([2, 4, 1], 3, {2: "b", 4: "d", 1: "a"},
                          [2, 4, 1], True))



class Collects(unittest.TestCase):
    def test_list_and_sorted_of_an_element(self):
        def go(e):
            kids = list(e)
            return ([k.get("n") for k in kids],
                    [k.get("n") for k in sorted(e, key=lambda k: -int(k.get("n")))],
                    kids[0] is e[0])
        root = ET.Element("r")
        for i in range(5):
            ET.SubElement(root, "c", n=str(i))
        self.assertEqual(warm(go, root),
                         (["0", "1", "2", "3", "4"], ["4", "3", "2", "1", "0"],
                          True))
        self.assertEqual(warm(lambda: list(ET.Element("x"))), [])

    def test_element_changed_after_list(self):
        def go():
            root = ET.Element("r")
            a = ET.SubElement(root, "a")
            kids = list(root)
            root.append(ET.Element("b"))
            root.remove(a)
            return [k.tag for k in kids], [k.tag for k in root]
        self.assertEqual(warm(go), (["a"], ["b"]))

    def test_element_subclass_with_iter(self):
        class E(ET.Element):
            def __iter__(self):
                return iter(["x"])
        self.assertEqual(warm(lambda: list(E("r"))), ["x"])


class TakingTurns(unittest.TestCase):
    def test_dictreader_and_deque(self):
        text = "a,b\n1,2\n3,4\n"
        def go():
            d = collections.deque([10, 20])
            rows = []
            for row, x in zip(csv.DictReader(io.StringIO(text)), d):
                rows.append((row["a"], x, next(iter(d))))
            return rows
        self.assertEqual(warm(go), [("1", 10, 10), ("3", 20, 10)])


if __name__ == "__main__":
    unittest.main()
