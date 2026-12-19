"""`enumerate`, `zip`, `iter()` and `next()` over the iterators of dicts,
their views, `Counter`, `defaultdict`, `OrderedDict` and its views,
`deque` and `xml.etree` elements, in warm code: every item in order, the end of a `zip` that
holds an item from its first source, a source mutated during iteration
(an `enumerate` raising as its source does), and strict `zip`."""
import collections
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


class Obj:
    def __init__(self, n):
        self.n = n

    def __eq__(self, other):
        return isinstance(other, Obj) and other.n == self.n

    def __hash__(self):
        return hash(self.n)

    def __repr__(self):
        return f"Obj({self.n})"


KEYS = [Obj(i) for i in range(6)] + ["s", (1, 2), 7]


class ElemIter:
    """`elem.iter()` made afresh on each `iter()`."""
    def __init__(self, elem):
        self.elem = elem

    def __iter__(self):
        return self.elem.iter()


def sources():
    d = {k: [i] for i, k in enumerate(KEYS)}
    root = ET.Element("r")
    for i in range(9):
        ET.SubElement(root, "c", n=str(i))
    od = collections.OrderedDict(d)
    return {
        "dict": (d, list(d)),
        "keys": (d.keys(), list(d)),
        "values": (d.values(), list(d.values())),
        "items": (d.items(), list(d.items())),
        "counter": (collections.Counter(KEYS), list(KEYS)),
        "ddict": (collections.defaultdict(list, d), list(d)),
        "odict": (od, list(od)),
        "odkeys": (od.keys(), list(od)),
        "odvalues": (od.values(), list(od.values())),
        "oditems": (od.items(), list(od.items())),
        "deque": (collections.deque(KEYS), list(KEYS)),
        "element": (root, list(root)),
        "elem_iter": (ElemIter(root), [root] + list(root)),
    }


class Adapters(unittest.TestCase):
    def each(self, check):
        for name, (src, want) in sources().items():
            with self.subTest(name):
                check(src, want)

    def test_enumerate(self):
        def go(src):
            return [(i, x) for i, x in enumerate(src)]
        self.each(lambda src, want: self.assertEqual(
            warm(go, src), list(enumerate(want))))

    def test_enumerate_unpacked_in_loop(self):
        def go(src):
            out = []
            for i, x in enumerate(src, 5):
                out.append((i, x))
            return out
        self.each(lambda src, want: self.assertEqual(
            warm(go, src), list(enumerate(want, 5))))

    def test_zip_with_a_list(self):
        def go(src, other):
            out = []
            for x, y in zip(src, other):
                out.append((x, y))
            return out
        def check(src, want):
            self.assertEqual(warm(go, src, range(100)),
                             list(zip(want, range(100))))
            self.assertEqual(warm(go, range(100), src),
                             list(zip(range(100), want)))
        self.each(check)

    def test_zip_two_containers(self):
        def go(a, b):
            return [p for p in zip(a, b)]
        srcs = sources()
        for x in ("dict", "deque", "odict", "items"):
            for y in ("values", "counter", "oditems"):
                with self.subTest((x, y)):
                    self.assertEqual(warm(go, srcs[x][0], srcs[y][0]),
                                     list(zip(srcs[x][1], srcs[y][1])))

    def test_zip_shorter_second_holds_first_item(self):
        # zip takes the first source's item before finding the second at
        # its end: that item is gone from the first source.
        def go(src, n):
            it = iter(src)
            pairs = []
            for x, y in zip(it, range(n)):
                pairs.append((x, y))
            return pairs, list(it)
        def check(src, want):
            for n in (0, 1, 3):
                self.assertEqual(warm(go, src, n),
                                 (list(zip(want, range(n))), want[n + 1:]))
        self.each(check)

    def test_zip_one_iterator_twice(self):
        def go(src):
            it = iter(src)
            return [p for p in zip(it, it)]
        self.each(lambda src, want: self.assertEqual(
            warm(go, src), list(zip(want[::2], want[1::2]))))

    def test_strict_zip(self):
        def go(src, n):
            try:
                return [p for p in zip(src, range(n), strict=True)]
            except ValueError as e:
                return str(e)
        def check(src, want):
            m = len(want)
            self.assertEqual(warm(go, src, m), list(zip(want, range(m))))
            self.assertEqual(warm(go, src, m - 1),
                             "zip() argument 2 is shorter than argument 1")
            self.assertEqual(warm(go, src, m + 1),
                             "zip() argument 2 is longer than argument 1")
        self.each(check)

    def test_iter_and_next(self):
        def go(src):
            it = iter(src)
            out = [next(it), next(it)]
            out.append(next(it, "dflt"))
            out.extend(it)
            out.append(next(it, "end"))
            return out
        self.each(lambda src, want: self.assertEqual(
            warm(go, src), want + ["end"] if len(want) < 3 else
            want[:3] + want[3:] + ["end"]))

    def test_next_at_end_raises(self):
        def go(src):
            it = iter(src)
            for _ in it:
                pass
            try:
                next(it)
            except StopIteration:
                return "stop"
        self.each(lambda src, want: self.assertEqual(warm(go, src), "stop"))


class Mutation(unittest.TestCase):
    def run_mutating(self, make, mutate, adapter):
        def go():
            src = make()
            out = []
            try:
                for i, x in adapter(src):
                    out.append(i)
                    if i == 2:
                        mutate(src)
            except RuntimeError as e:
                return out, str(e)
            return out, None
        return warm(go)

    def test_dict_grows_under_enumerate(self):
        got = self.run_mutating(
            lambda: dict.fromkeys(range(6)),
            lambda d: d.__setitem__(99, 0), enumerate)
        self.assertEqual(got, ([0, 1, 2],
                               "dictionary changed size during iteration"))

    def test_dict_grows_under_enumerate_cold(self):
        d = dict.fromkeys(range(6))
        out = []
        with self.assertRaisesRegex(RuntimeError, "changed size"):
            for i, k in enumerate(d.items()):
                out.append(i)
                if i == 1:
                    d["new"] = 1
        self.assertEqual(out, [0, 1])
        s = set(range(4))
        with self.assertRaisesRegex(RuntimeError, "Set changed size"):
            for i, k in enumerate(s):
                if i == 1:
                    s.add(10)

    def test_counter_grows_under_zip(self):
        got = self.run_mutating(
            lambda: collections.Counter(range(6)),
            lambda c: c.__setitem__(99, 1),
            lambda c: zip(range(100), c.values()))
        self.assertEqual(got, ([0, 1, 2],
                               "dictionary changed size during iteration"))

    def test_odict_grows_under_enumerate(self):
        got = self.run_mutating(
            lambda: collections.OrderedDict.fromkeys(range(6)),
            lambda d: d.__setitem__(99, 0), enumerate)
        self.assertEqual(got, ([0, 1, 2],
                               "OrderedDict mutated during iteration"))

    def test_deque_grows_under_enumerate(self):
        got = self.run_mutating(
            lambda: collections.deque(range(6)),
            lambda d: d.append(99), enumerate)
        self.assertEqual(got, ([0, 1, 2],
                               "deque mutated during iteration"))

    def test_deque_rotated_under_zip(self):
        got = self.run_mutating(
            lambda: collections.deque(range(6)),
            lambda d: d.rotate(1), lambda d: zip(range(100), d))
        self.assertEqual(got, ([0, 1, 2],
                               "deque mutated during iteration"))

    def test_value_replaced_under_zip(self):
        # Replacing a value changes neither size nor keys: the walk goes on
        # and sees the new value.
        def go():
            d = dict.fromkeys(range(5), 0)
            out = []
            for i, v in zip(range(100), d.values()):
                out.append(v)
                if i < 4:
                    d[i + 1] = "new"
            return out
        self.assertEqual(warm(go), [0, "new", "new", "new", "new"])


class Elements(unittest.TestCase):
    def test_children_removed_under_zip(self):
        def go():
            root = ET.Element("r")
            kids = [ET.SubElement(root, "c", n=str(i)) for i in range(6)]
            out = []
            for i, e in zip(range(100), root):
                out.append(e.get("n"))
                if i == 1:
                    root.remove(kids[0])
            return out
        self.assertEqual(warm(go), ["0", "1", "3", "4", "5"])


class Subclasses(unittest.TestCase):
    def test_deque_subclass_with_python_iter(self):
        class D(collections.deque):
            def __iter__(self):
                yield from reversed(list(collections.deque.__iter__(self)))
        def go(d):
            it = iter(d)
            return [next(it)] + [p for p in enumerate(it)]
        self.assertEqual(warm(go, D([1, 2, 3])), [3, (0, 2), (1, 1)])

    def test_odict_subclass_with_python_iter(self):
        class O(collections.OrderedDict):
            def __iter__(self):
                return iter(["x", "y"])
        def go(d):
            it = iter(d)
            return [next(it)] + list(zip(it, d))
        self.assertEqual(warm(go, O(a=1)), ["x", ("y", "x")])


if __name__ == "__main__":
    unittest.main()
