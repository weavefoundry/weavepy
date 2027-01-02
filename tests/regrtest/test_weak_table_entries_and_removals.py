"""Weak tables make and remove their entries natively.

`WeakSet.add` and `WeakKeyDictionary.__setitem__` build the reference for a
new item without their Python methods' frames, and the tables' removal
closures (the callbacks of those references) have native twins. A weakref
callback also runs with the dispatch loop quiet again. These tests pin what
must not change: which entries exist, when they go, which callback a
reference carries, and every case that still has to take the Python path
(value-equal keys, subclasses, replaced callbacks, tables that died first).
"""

import gc
import sys
import unittest
import weakref

N = 3000


class Plain:
    def __init__(self, tag=None):
        self.tag = tag


class ByValue:
    def __init__(self, value):
        self.value = value

    def __eq__(self, other):
        return isinstance(other, ByValue) and self.value == other.value

    def __hash__(self):
        return hash(self.value)


def collect():
    gc.collect()


class WeakSetEntries(unittest.TestCase):
    def test_add_and_membership(self):
        ws = weakref.WeakSet()
        items = [Plain(i) for i in range(10)]
        for item in items:
            ws.add(item)
        self.assertEqual(len(ws), 10)
        self.assertTrue(all(item in ws for item in items))
        self.assertNotIn(Plain(0), ws)
        self.assertEqual(sorted(item.tag for item in ws), list(range(10)))
        ws.add(items[3])
        self.assertEqual(len(ws), 10)

    def test_entries_go_with_their_items(self):
        ws = weakref.WeakSet()
        items = [Plain(i) for i in range(10)]
        for item in items:
            ws.add(item)
        del items[::2], item
        collect()
        self.assertEqual(sorted(item.tag for item in ws), [1, 3, 5, 7, 9])
        self.assertEqual(len(ws.data), 5)
        items.clear()
        collect()
        self.assertEqual((len(ws), len(ws.data)), (0, 0))

    def test_hot_add_and_death(self):
        ws = weakref.WeakSet()
        keep = Plain("keep")
        ws.add(keep)
        for i in range(N):
            o = Plain(i)
            ws.add(o)
            del o
        collect()
        self.assertEqual([item.tag for item in ws], ["keep"])
        self.assertEqual(len(ws.data), 1)

    def test_reference_carries_the_tables_callback(self):
        ws = weakref.WeakSet()
        o = Plain()
        ws.add(o)
        (r,) = ws.data
        self.assertIs(type(r), weakref.ref)
        self.assertIs(r(), o)
        self.assertIs(r.__callback__, ws._remove)
        self.assertEqual(hash(r), hash(o))

    def test_replaced_callback_is_the_one_called(self):
        ws = weakref.WeakSet()
        seen = []
        original = ws._remove

        def remove(item):
            seen.append(item)
            original(item)

        ws._remove = remove
        o = Plain()
        ws.add(o)
        (r,) = ws.data
        self.assertIs(r.__callback__, remove)
        del o
        collect()
        self.assertEqual(seen, [r])
        self.assertEqual(len(ws), 0)

    def test_value_equal_items_take_the_python_path(self):
        ws = weakref.WeakSet()
        a, b = ByValue(1), ByValue(1)
        ws.add(a)
        ws.add(b)
        self.assertEqual(len(ws), 1)
        self.assertIn(ByValue(1), ws)
        del a
        collect()
        self.assertEqual(len(ws), 0)
        ws.add(b)
        self.assertEqual([item.value for item in ws], [1])

    def test_subclass_and_replaced_data(self):
        class Tracking(weakref.WeakSet):
            pass

        ws = Tracking()
        o = Plain()
        ws.add(o)
        self.assertIn(o, ws)
        del o
        collect()
        self.assertEqual(len(ws), 0)

        plain = weakref.WeakSet()
        kept = Plain()
        plain.add(kept)
        plain.data = set(plain.data)
        o = Plain()
        plain.add(o)
        self.assertEqual(len(plain.data), 2)
        del o
        collect()
        self.assertEqual([item is kept for item in plain], [True])

    def test_table_gone_before_its_items(self):
        ws = weakref.WeakSet()
        items = [Plain(i) for i in range(5)]
        for item in items:
            ws.add(item)
        del ws, item
        collect()
        items.clear()
        collect()

    def test_items_that_cannot_be_referenced(self):
        ws = weakref.WeakSet()
        for bad in ([], 5, "s", (1, 2)):
            with self.assertRaises(TypeError):
                ws.add(bad)
        self.assertEqual(len(ws), 0)

    def test_death_while_iterating(self):
        ws = weakref.WeakSet()
        items = [Plain(i) for i in range(20)]
        for item in items:
            ws.add(item)
        del item
        seen = 0
        for item in ws:
            seen += 1
            if items:
                items.pop()
        del item
        collect()
        self.assertGreaterEqual(seen, 1)
        self.assertEqual(len(ws), len(items))

    def test_set_operations_still_work(self):
        a, b, c = Plain("a"), Plain("b"), Plain("c")
        left = weakref.WeakSet([a, b])
        right = weakref.WeakSet([b, c])
        self.assertEqual({x.tag for x in left | right}, {"a", "b", "c"})
        self.assertEqual({x.tag for x in left & right}, {"b"})
        left.discard(a)
        left.remove(b)
        self.assertEqual(len(left), 0)
        with self.assertRaises(KeyError):
            left.remove(c)


class WeakKeyDictionaryEntries(unittest.TestCase):
    def test_store_lookup_and_overwrite(self):
        d = weakref.WeakKeyDictionary()
        keys = [Plain(i) for i in range(8)]
        for k in keys:
            d[k] = k.tag * 2
        self.assertEqual([d[k] for k in keys], [i * 2 for i in range(8)])
        d[keys[2]] = "again"
        self.assertEqual((d[keys[2]], len(d)), ("again", 8))
        self.assertEqual(d.get(Plain()), None)
        (r,) = [r for r in d.data if r() is keys[0]]
        self.assertIs(r.__callback__, d._remove)

    def test_entries_go_with_their_keys(self):
        d = weakref.WeakKeyDictionary()
        keys = [Plain(i) for i in range(8)]
        for k in keys:
            d[k] = k.tag
        del keys[:4], k
        collect()
        self.assertEqual(sorted(d.values()), [4, 5, 6, 7])
        self.assertEqual(len(d.data), 4)

    def test_hot_store_and_death(self):
        d = weakref.WeakKeyDictionary()
        keep = Plain("keep")
        d[keep] = 0
        for i in range(N):
            k = Plain(i)
            d[k] = i
            del k
        collect()
        self.assertEqual(list(d.values()), [0])
        self.assertEqual(len(d.data), 1)

    def test_value_released_with_its_entry(self):
        d = weakref.WeakKeyDictionary()
        k, v = Plain("k"), Plain("v")
        probe = weakref.ref(v)
        d[k] = v
        del v
        collect()
        self.assertIsNotNone(probe())
        del k
        collect()
        self.assertIsNone(probe())

    def test_value_equal_keys(self):
        d = weakref.WeakKeyDictionary()
        a, b = ByValue("x"), ByValue("x")
        d[a] = 1
        d[b] = 2
        self.assertEqual((len(d), d[a]), (1, 2))
        del a
        collect()
        self.assertEqual(len(d), 0)

    def test_table_gone_before_its_keys(self):
        d = weakref.WeakKeyDictionary()
        keys = [Plain(i) for i in range(5)]
        for k in keys:
            d[k] = 1
        del d, k
        collect()
        keys.clear()
        collect()


class WeakValueDictionaryEntries(unittest.TestCase):
    def test_entries_go_with_their_values(self):
        d = weakref.WeakValueDictionary()
        values = [Plain(i) for i in range(8)]
        for v in values:
            d[v.tag] = v
        del values[::2], v
        collect()
        self.assertEqual(sorted(d), [1, 3, 5, 7])
        self.assertEqual(len(d.data), 4)

    def test_rebound_key_keeps_its_live_value(self):
        d = weakref.WeakValueDictionary()
        for i in range(N):
            v = Plain(i)
            d[i & 3] = v
        collect()
        self.assertEqual(list(d.items()), [((N - 1) & 3, v)])
        first = Plain("first")
        d["k"] = first
        second = Plain("second")
        d["k"] = second
        del first
        collect()
        self.assertIs(d["k"], second)

    def test_keys_with_their_own_equality(self):
        d = weakref.WeakValueDictionary()
        v = Plain()
        d[ByValue(1)] = v
        d[(1, 2)] = v
        d[1.5] = v
        self.assertEqual(len(d), 3)
        del v
        collect()
        self.assertEqual(len(d), 0)


class Callbacks(unittest.TestCase):
    def test_callback_runs_once_with_its_reference(self):
        seen = []
        o = Plain()
        r = weakref.ref(o, seen.append)
        del o
        collect()
        self.assertEqual(seen, [r])
        self.assertIsNone(r())

    def test_hot_callbacks(self):
        count = [0]

        def cb(r):
            count[0] += 1

        for _ in range(N):
            o = Plain()
            r = weakref.ref(o, cb)
            del o
        collect()
        self.assertEqual(count[0], N)

    def test_callbacks_that_make_more_dead_references(self):
        log = []

        def inner(r):
            log.append("inner")

        def outer(r):
            log.append("outer")
            o = Plain()
            keep.append(weakref.ref(o, inner))
            del o

        keep = []
        for _ in range(50):
            o = Plain()
            r = weakref.ref(o, outer)
            del o
        collect()
        self.assertEqual((log.count("outer"), log.count("inner")), (50, 50))

    def test_callback_error_goes_to_the_unraisable_hook(self):
        caught = []
        old = sys.unraisablehook
        sys.unraisablehook = caught.append
        try:

            def bad(r):
                raise LookupError("in callback")

            o = Plain()
            r = weakref.ref(o, bad)
            del o
            collect()
        finally:
            sys.unraisablehook = old
        self.assertEqual(len(caught), 1)
        self.assertIsInstance(caught[0].exc_value, LookupError)
        caught.clear()

    def test_callback_calls_run_python_normally(self):
        totals = []

        def helper(xs):
            return sum(x * 2 for x in xs)

        def cb(r):
            totals.append(helper(range(10)) + len(sorted([3, 1, 2], key=lambda v: -v)))

        for _ in range(200):
            o = Plain()
            r = weakref.ref(o, cb)
            del o
        collect()
        self.assertEqual(totals, [93] * 200)

    def test_finalize(self):
        log = []
        o = Plain()
        f = weakref.finalize(o, log.append, "gone")
        self.assertTrue(f.alive)
        del o
        collect()
        self.assertEqual((log, f.alive), (["gone"], False))


if __name__ == "__main__":
    unittest.main()
