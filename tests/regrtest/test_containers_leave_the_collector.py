"""Lists, dicts, and sets leave the collector's books as they die, and what
their address holds next is tracked, counted, and collected on its own."""
import gc
import threading
import unittest
import weakref


class Node:
    pass


def rows(n):
    total = 0
    for i in range(n):
        row = [i, [i + 1], {"k": [i]}]
        total += row[1][0] + row[2]["k"][0]
    return total


def swaps(n):
    # (The same places hold a list, then a dict, then a set.)
    seen = 0
    for i in range(n):
        a = [[i]]
        a = {"a": [i]}
        a = {(i, "x")}
        seen += len(a)
    return seen


def kept(n):
    keep = []
    for i in range(n):
        keep.append([i, [i]])
        if i % 3 == 0:
            keep.pop(0)
    return keep


def rings(n):
    marks = []
    for i in range(n):
        node = Node()
        marks.append(weakref.ref(node))
        a = [node]
        b = {"a": a}
        s = (b,)
        a.append(s)
        if i % 2:
            a.append({1, 2, 3})
    return marks


class Books(unittest.TestCase):
    def test_short_lived(self):
        self.assertEqual(rows(30000), sum(2 * i + 1 for i in range(30000)))
        self.assertEqual(swaps(30000), 30000)

    def test_kept(self):
        keep = kept(20000)
        gc.collect()
        self.assertTrue(all(len(x) == 2 and x[1] == [x[0]] for x in keep))
        self.assertTrue(all(gc.is_tracked(x) for x in keep))

    def test_rings_are_collected(self):
        for n in (1, 7, 700, 9000):
            marks = rings(n)
            gc.collect()
            self.assertEqual(sum(m() is not None for m in marks), 0, n)

    def test_rings_amid_live_rows(self):
        keep = kept(5000)
        marks = rings(2000)
        more = kept(5000)
        gc.collect()
        self.assertFalse(any(m() is not None for m in marks))
        self.assertTrue(all(x[1] == [x[0]] for x in keep + more))

    def test_get_objects(self):
        mine = [Node()]
        table = {"mine": mine}
        # (Many others die first.)
        rows(3000)
        ids = {id(o) for o in gc.get_objects()}
        self.assertIn(id(mine), ids)
        self.assertIn(id(table), ids)
        self.assertIn(mine, gc.get_referents(table))
        self.assertTrue(any(r is table for r in gc.get_referrers(mine)))

    def test_untracked_and_reborn(self):
        was = gc.isenabled()
        gc.disable()
        try:
            for i in range(2000):
                a = [Node()]
                self.assertTrue(gc.is_tracked(a))
                a.append(a)
                a.pop()
                del a
            before = len(gc.get_objects())
            held = [[Node()] for _ in range(100)]
            after = len(gc.get_objects())
            self.assertGreaterEqual(after - before, 100)
            del held
            self.assertLessEqual(len(gc.get_objects()), before + 50)
        finally:
            if was:
                gc.enable()

    def test_collections_in_between(self):
        out = []
        for i in range(300):
            row = [i, [i], {"i": [i]}]
            out.append(row)
            if i % 10 == 0:
                gc.collect(i // 10 % 3)
            if i % 4 == 0:
                out.pop(len(out) // 2)
        self.assertTrue(all(r[1] == [r[0]] and r[2] == {"i": [r[0]]} for r in out))

    def test_changed_while_young(self):
        for n in (10, 5000):
            tables = []
            for i in range(n):
                d = {}
                d["self"] = d
                s = set()
                s.add((i,))
                lst = []
                lst.extend([d, s])
                d["list"] = lst
                if i % 100 == 0:
                    tables.append(d)
            del d, s, lst
            gc.collect()
            for d in tables:
                self.assertIs(d["self"], d)
                self.assertIs(d["list"][0], d)
                self.assertEqual(len(d["list"][1]), 1)

    def test_deep_chain(self):
        chain = None
        for _ in range(200000):
            chain = [chain]
        gc.collect()
        del chain
        self.assertEqual(rows(100), 10000)

    def test_threads(self):
        problems = []

        def work(k):
            try:
                for _ in range(5):
                    if rows(2000) != 4000000:
                        problems.append("rows")
                    got = kept(1000)
                    if not all(x[1] == [x[0]] for x in got):
                        problems.append("kept")
                    marks = rings(100)
                    gc.collect()
                    if any(m() is not None for m in marks):
                        # (Another thread's collection may hold them still.)
                        gc.collect()
            except Exception as e:
                problems.append(repr(e))

        threads = [threading.Thread(target=work, args=(k,)) for k in range(6)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(problems, [])

    def test_shared_between_threads(self):
        box = []
        done = threading.Event()

        def fill():
            for i in range(5000):
                box.append([i, {"i": [i]}])
            done.set()

        t = threading.Thread(target=fill)
        t.start()
        seen = 0
        while not done.is_set() or box:
            if box:
                row = box.pop()
                self.assertEqual(row[1]["i"], [row[0]])
                seen += 1
                row = None
        t.join()
        self.assertEqual(seen, 5000)

    def test_weak_values_and_callbacks(self):
        gone = []

        def make(i):
            node = Node()
            node.ring = [node, {"n": node}]
            return weakref.ref(node, lambda _, i=i: gone.append(i))

        refs = [make(i) for i in range(500)]
        gc.collect()
        self.assertEqual(sorted(gone), list(range(500)))
        self.assertTrue(all(r() is None for r in refs))


if __name__ == "__main__":
    unittest.main()
