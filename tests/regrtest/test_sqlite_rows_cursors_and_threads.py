"""sqlite3 rows, cursors and statements read in place, and connections that
wait for one another's locks from several threads."""

import gc
import os
import sqlite3
import sys
import tempfile
import threading
import unittest
import weakref


def make(factory=None, rows=30, **kw):
    cx = sqlite3.connect(":memory:", **kw)
    cx.row_factory = factory
    cx.execute("create table t(id integer primary key, Name text, v real)")
    cx.executemany(
        "insert into t(Name, v) values(?, ?)",
        [("name %d" % i, i * 0.5) for i in range(rows)],
    )
    cx.commit()
    return cx


class Rows(unittest.TestCase):
    def setUp(self):
        self.cx = make(sqlite3.Row)
        self.addCleanup(self.cx.close)

    def test_reads_when_hot(self):
        total = 0
        for _ in range(60):
            for row in self.cx.execute("select * from t"):
                self.assertEqual(row[0], row["id"])
                self.assertEqual(row[1], row["NAME"])
                self.assertEqual(row[-1], row["v"])
                self.assertEqual(row[1:], (row["name"], row["V"]))
                total += row["id"]
        self.assertEqual(total, 60 * sum(range(1, 31)))

    def test_conversions(self):
        for _ in range(100):
            row = self.cx.execute("select * from t where id = 3").fetchone()
            want = (3, "name 2", 1.0)
            self.assertEqual(tuple(row), want)
            self.assertEqual(list(row), list(want))
            self.assertEqual([x for x in row], list(want))
            self.assertEqual((*row,), want)
            self.assertEqual(row.keys(), ["id", "Name", "v"])
            self.assertEqual(dict(row), {"id": 3, "Name": "name 2", "v": 1.0})
            self.assertEqual({**row}, dict(row))
            self.assertEqual(len(row), 3)
            self.assertIn(1.0, row)
            a, b, c = row
            self.assertEqual((a, b, c), want)
            self.assertEqual(sorted(row, key=str), sorted(want, key=str))

    def test_errors(self):
        row = self.cx.execute("select * from t").fetchone()
        for _ in range(100):
            with self.assertRaises(IndexError):
                row[3]
            with self.assertRaises(IndexError):
                row[-4]
            with self.assertRaises(IndexError):
                row["nope"]
            with self.assertRaises(IndexError):
                row[1.5]
            with self.assertRaises(IndexError):
                row[2 ** 1000]
        with self.assertRaises(TypeError):
            row["id"] = 1
        with self.assertRaises(TypeError):
            sqlite3.Row(self.cx, ())
        with self.assertRaises(TypeError):
            sqlite3.Row(self.cx.cursor(), [])

    def test_equality_and_hash(self):
        q = "select id, name from t where id = 1"
        a = self.cx.execute(q).fetchone()
        b = self.cx.execute(q).fetchone()
        c = self.cx.execute("select id, name as other from t where id = 1")
        c = c.fetchone()
        for _ in range(50):
            self.assertEqual(a, b)
            self.assertFalse(a != b)
            self.assertEqual(hash(a), hash(b))
            self.assertNotEqual(a, c)
            self.assertNotEqual(a, (1, "name 0"))
        self.assertEqual(len({a, b, c}), 2)

    def test_duplicate_names_read_the_first(self):
        row = self.cx.execute("select 1 as a, 2 as a, 3 as b").fetchone()
        self.assertEqual((row["a"], row["A"], row["b"]), (1, 1, 3))
        self.assertEqual(row.keys(), ["a", "a", "b"])
        self.assertEqual(tuple(row), (1, 2, 3))

    def test_subclass(self):
        class Named(sqlite3.Row):
            def __getattr__(self, name):
                try:
                    return self[name]
                except IndexError:
                    raise AttributeError(name) from None

            def __iter__(self):
                return iter(["mine"])

        self.cx.row_factory = Named
        for _ in range(100):
            row = self.cx.execute("select * from t where id = 2").fetchone()
            self.assertIs(type(row), Named)
            self.assertEqual((row.id, row.v), (2, 0.5))
            self.assertFalse(hasattr(row, "missing"))
            self.assertEqual(list(row), ["mine"])
            self.assertEqual(tuple(row), ("mine",))

    def test_row_outlives_everything(self):
        cx = make(sqlite3.Row)
        rows = cx.execute("select * from t").fetchall()
        cx.close()
        del cx
        gc.collect()
        self.assertEqual(rows[4]["name"], "name 4")
        self.assertEqual(tuple(rows[-1]), (30, "name 29", 14.5))

    def test_python_factory_reads_description(self):
        self.cx.row_factory = lambda cur, row: {
            d[0]: v for d, v in zip(cur.description, row)
        }
        for _ in range(20):
            got = self.cx.execute("select id, v from t where id < 3").fetchall()
            self.assertEqual(got, [{"id": 1, "v": 0.0}, {"id": 2, "v": 0.5}])


class Cursors(unittest.TestCase):
    def test_description_follows_the_schema(self):
        cx = make()
        self.addCleanup(cx.close)
        q = "select * from t where id = 1"
        for _ in range(5):
            self.assertEqual(len(cx.execute(q).description), 3)
        cx.execute("alter table t add column extra text default 'x'")
        for _ in range(5):
            cur = cx.execute(q)
            self.assertEqual([d[0] for d in cur.description],
                             ["id", "Name", "v", "extra"])
            self.assertEqual(cur.fetchone(), (1, "name 0", 0.0, "x"))
        cx.execute("alter table t rename column v to w")
        self.assertEqual(cx.execute(q).description[2][0], "w")

    def test_dropped_cursors_let_go(self):
        # A cursor dropped with rows left to read holds no read lock and
        # leaves its statement ready for the next of the same text.
        cx = make()
        self.addCleanup(cx.close)
        for i in range(200):
            self.assertEqual(
                cx.execute("select id from t order by id").fetchone(), (1,)
            )
        cx.execute("drop table t")
        cx.execute("create table t(id)")
        cx.execute("insert into t values(7)")
        self.assertEqual(
            cx.execute("select id from t order by id").fetchall(), [(7,)]
        )

    def test_dropped_after_close(self):
        cx = make()
        cur = cx.execute("select * from t")
        next(cur)
        cx.close()
        with self.assertRaises(sqlite3.ProgrammingError):
            cur.fetchone()
        del cur
        cx = make()
        cur = cx.execute("select * from t")
        next(cur)
        del cx
        self.assertEqual(len(cur.fetchall()), 29)

    def test_weakref_and_subclass(self):
        cx = make()
        self.addCleanup(cx.close)
        seen = []
        cur = cx.cursor()
        ref = weakref.ref(cur, lambda r: seen.append("gone"))
        self.assertIs(ref(), cur)
        del cur
        gc.collect()
        self.assertIsNone(ref())
        self.assertEqual(seen, ["gone"])

        class Mine(sqlite3.Cursor):
            def __del__(self):
                seen.append("del")

        cur = cx.cursor(Mine)
        cur.execute("select 1")
        del cur
        gc.collect()
        self.assertEqual(seen, ["gone", "del"])

    def test_closed_and_uninitialized(self):
        cx = make()
        cur = cx.cursor()
        cur.close()
        with self.assertRaises(sqlite3.ProgrammingError):
            cur.execute("select 1")
        bare = sqlite3.Cursor.__new__(sqlite3.Cursor)
        with self.assertRaises(sqlite3.ProgrammingError):
            bare.fetchone()
        del bare
        cx.close()
        with self.assertRaises(sqlite3.ProgrammingError):
            cx.execute("select 1")
        with self.assertRaises(sqlite3.ProgrammingError):
            cx.cursor()
        cx.close()

    def test_nested_use_of_one_statement(self):
        cx = make()
        self.addCleanup(cx.close)
        q = "select id from t where id <= 4"
        pairs = [(a, b) for (a,) in cx.execute(q) for (b,) in cx.execute(q)]
        self.assertEqual(
            pairs, [(a, b) for a in range(1, 5) for b in range(1, 5)]
        )

    def test_parameters(self):
        cx = make()
        self.addCleanup(cx.close)
        for i in range(1, 25):
            self.assertEqual(
                cx.execute("select v from t where id = ?", (i,)).fetchone(),
                ((i - 1) * 0.5,),
            )
            self.assertEqual(
                cx.execute("select v from t where id = :i", {"i": i}).fetchone(),
                ((i - 1) * 0.5,),
            )
        with self.assertRaises(sqlite3.ProgrammingError):
            cx.execute("select ?", ())
        with self.assertRaises(sqlite3.ProgrammingError):
            cx.execute("select :a", {"b": 1})
        self.assertEqual(
            cx.execute("select ?, ?, ?, ?", (None, "\xe9", b"\0a", 1.5)).fetchone(),
            (None, "\xe9", b"\0a", 1.5),
        )
        # A failed statement leaves the next run of its text sound.
        for _ in range(3):
            with self.assertRaises(sqlite3.IntegrityError):
                cx.execute("insert into t(id) values(?)", (1,))
        cx.execute("insert into t(id) values(?)", (1000,))


class Threads(unittest.TestCase):
    def test_waits_for_another_threads_lock(self):
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "db")
            first = sqlite3.connect(path, timeout=30, check_same_thread=False)
            first.execute("create table t(x)")
            first.commit()
            first.execute("insert into t values(1)")
            started = threading.Event()
            errors = []

            def other():
                try:
                    cx = sqlite3.connect(path, timeout=30)
                    started.set()
                    with cx:
                        cx.execute("insert into t values(2)")
                    cx.close()
                except BaseException as e:
                    errors.append(e)

            t = threading.Thread(target=other)
            t.start()
            started.wait(30)
            # Work goes on here while the other thread waits.
            n = sum(i & 1 for i in range(200000))
            self.assertEqual(n, 100000)
            first.commit()
            t.join(60)
            self.assertFalse(t.is_alive())
            self.assertEqual(errors, [])
            self.assertEqual(
                first.execute("select x from t order by x").fetchall(),
                [(1,), (2,)],
            )
            first.close()

    def test_timeout_raises(self):
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "db")
            a = sqlite3.connect(path)
            b = sqlite3.connect(path, timeout=0.05)
            a.execute("create table t(x)")
            a.commit()
            a.execute("insert into t values(1)")
            with self.assertRaisesRegex(sqlite3.OperationalError, "locked"):
                b.execute("insert into t values(2)")
            a.commit()
            b.execute("insert into t values(2)")
            b.commit()
            a.close()
            b.close()

    def test_one_connection_shared(self):
        cx = sqlite3.connect(":memory:", check_same_thread=False)
        cx.execute("create table t(x)")
        lock = threading.Lock()
        errors = []

        def work(k):
            try:
                for i in range(150):
                    with lock:
                        cx.execute("insert into t values(?)", (k * 1000 + i,))
                    cx.execute("select count(*) from t").fetchone()
            except BaseException as e:
                errors.append(e)

        ts = [threading.Thread(target=work, args=(k,)) for k in range(4)]
        for t in ts:
            t.start()
        for t in ts:
            t.join(60)
        self.assertEqual(errors, [])
        self.assertEqual(
            cx.execute("select count(*), count(distinct x) from t").fetchone(),
            (600, 600),
        )
        cx.close()

    def test_same_thread_check(self):
        cx = make()
        self.addCleanup(cx.close)
        cur = cx.cursor()
        got = []

        def other():
            for f in (
                lambda: cx.execute("select 1"),
                lambda: cur.execute("select 1"),
                cx.commit,
                cx.close,
            ):
                try:
                    f()
                except sqlite3.ProgrammingError:
                    got.append(True)
                else:
                    got.append(False)

        t = threading.Thread(target=other)
        t.start()
        t.join(30)
        self.assertEqual(got, [True] * 4)


if __name__ == "__main__":
    unittest.main()
