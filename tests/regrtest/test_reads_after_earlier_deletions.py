"""Reads of an instance that deleted an attribute set before the one read.

Such an instance keeps its values split over a table of the names it has
left, which instances that deleted the same way share, so its class's
positions no longer apply; compiled code remembers where the name sits in
that table and checks the name there before using it (every
`threading.Thread` deletes `_target`, `_args` and `_kwargs` when its
`run` ends). Each case reads in loops long enough to compile, through
instances whose layouts differ, and after the class or the instance
changes what the read must give. The last cases call a finished thread's
`join()` and `is_alive()` in such loops.
"""

import threading
import unittest

WARM = 3000


class Rec:
    def __init__(self, i):
        self.target = i
        self.args = (i,)
        self.name = "n%d" % i
        self.flag = i % 2 == 0


def finished(i):
    r = Rec(i)
    del r.target, r.args
    return r


def read_name(r):
    return r.name


def read_flag(r):
    return r.flag


class ReadsAfterDeletionsTests(unittest.TestCase):
    def test_reads_through_the_shrunken_layout(self):
        rs = [finished(i) for i in range(50)]
        total = 0
        for k in range(WARM):
            r = rs[k % 50]
            self.assertEqual(read_name(r), "n%d" % (k % 50))
            total += read_flag(r)
        self.assertEqual(total, WARM // 2)

    def test_mixed_layouts_at_one_site(self):
        whole = [Rec(i) for i in range(10)]
        shrunk = [finished(i) for i in range(10)]
        other = []
        for i in range(10):
            r = Rec(i)
            del r.flag
            other.append(r)
        for k in range(WARM):
            i = k % 10
            for r in (whole[i], shrunk[i], other[i]):
                self.assertEqual(read_name(r), "n%d" % i)

    def test_a_name_deleted_later_misses(self):
        rs = [finished(i) for i in range(4)]
        for k in range(WARM):
            read_name(rs[k % 4])
        del rs[1].name
        with self.assertRaises(AttributeError):
            read_name(rs[1])
        self.assertEqual(read_name(rs[2]), "n2")
        rs[1].name = "back"
        self.assertEqual(read_name(rs[1]), "back")

    def test_store_after_deletion_is_seen(self):
        r = finished(7)
        for k in range(WARM):
            r.name = k
            self.assertEqual(read_name(r), k)

    def test_class_property_shadows_the_dict(self):
        class Local:
            def __init__(self):
                self.a = 1
                self.b = 2

        def read_b(o):
            return o.b

        objs = []
        for i in range(8):
            o = Local()
            del o.a
            o.b = i
            objs.append(o)
        for k in range(WARM):
            self.assertEqual(read_b(objs[k % 8]), k % 8)
        Local.b = property(lambda self: "prop")
        for k in range(100):
            self.assertEqual(read_b(objs[k % 8]), "prop")
        del Local.b
        self.assertEqual(read_b(objs[3]), 3)

    def test_class_attribute_under_a_deleted_name(self):
        class Local:
            kind = "class"

            def __init__(self):
                self.kind = "own"
                self.x = 1

        def read_kind(o):
            return o.kind

        o = Local()
        p = Local()
        del p.kind
        for k in range(WARM):
            self.assertEqual(read_kind(o), "own")
            self.assertEqual(read_kind(p), "class")

    def test_vars_after_deletion(self):
        r = finished(3)
        for k in range(WARM):
            read_name(r)
        self.assertEqual(vars(r), {"name": "n3", "flag": False})
        vars(r)["name"] = "set through vars"
        self.assertEqual(read_name(r), "set through vars")


def noop():
    pass


class FinishedThreadTests(unittest.TestCase):
    def test_join_and_is_alive_of_finished_threads(self):
        ts = []
        for i in range(8):
            t = threading.Thread(target=noop, name="w%d" % i)
            t.start()
            t.join()
            ts.append(t)
        for k in range(WARM):
            t = ts[k % 8]
            t.join()
            t.join(0)
            t.join(timeout=0.0)
            self.assertFalse(t.is_alive())
            self.assertEqual(t.name, "w%d" % (k % 8))
            self.assertIsNotNone(t.ident)

    def test_join_before_start_still_raises(self):
        for k in range(WARM // 10):
            t = threading.Thread(target=noop)
            with self.assertRaises(RuntimeError):
                t.join()
            self.assertFalse(t.is_alive())

    def test_join_waits_for_a_running_thread(self):
        go = threading.Event()
        out = []

        def work():
            go.wait()
            out.append(1)

        for k in range(20):
            t = threading.Thread(target=work)
            t.start()
            self.assertTrue(t.is_alive())
            t.join(0)
            self.assertTrue(t.is_alive())
            go.set()
            t.join()
            self.assertFalse(t.is_alive())
            go.clear()
        self.assertEqual(len(out), 20)

    def test_join_current_thread_raises(self):
        errors = []

        def work():
            me = threading.current_thread()
            for k in range(200):
                try:
                    me.join()
                except RuntimeError:
                    errors.append(k)

        t = threading.Thread(target=work)
        t.start()
        t.join()
        self.assertEqual(len(errors), 200)


if __name__ == "__main__":
    unittest.main()
