"""Library objects that threads share without the interpreter's lock.

Each case runs in a process of its own: threads use one heap, counter,
reader, or function at once, and nothing may be lost or come twice.
"""

import os
import subprocess
import sys
import textwrap
import unittest

HELPERS = """
import threading
def at_once(work, threads=6):
    out, errors = [], []
    met = threading.Barrier(threads)
    def run(k):
        try:
            met.wait(60)
            out.append(work(k))
        except BaseException as e:
            errors.append(repr(e))
    ts = [threading.Thread(target=run, args=(k,)) for k in range(threads)]
    for t in ts:
        t.start()
    for t in ts:
        t.join()
    assert not errors, errors[:3]
    return out
"""


class Shared(unittest.TestCase):
    def check(self, code):
        argv = [sys.executable]
        if sys.implementation.name == "weavepy":
            argv += ["-X", "gil=0"]
        env = dict(os.environ)
        env.pop("PYTHON_GIL", None)
        r = subprocess.run(
            argv + ["-c", HELPERS + textwrap.dedent(code)],
            capture_output=True, text=True, env=env, timeout=240)
        self.assertEqual((r.returncode, r.stdout), (0, "done\n"), r.stderr)

    def test_heaps(self):
        self.check("""
            import heapq
            for make in (int, str, lambda v: (v % 7, v)):
                h = []
                at_once(lambda k: [heapq.heappush(h, make(i * 6 + k))
                                   for i in range(400)])
                want = sorted(make(i) for i in range(2400))
                assert sorted(h) == want
                assert all(h[(i - 1) // 2] <= h[i] for i in range(1, 2400))
                got = at_once(lambda k: [heapq.heappop(h)
                                         for i in range(400)])
                assert sorted(v for vs in got for v in vs) == want
                assert all(vs == sorted(vs) for vs in got)
                assert h == []
            class Key:
                def __init__(self, v):
                    self.v = v
                def __lt__(self, other):
                    return self.v < other.v
            h = [Key(i) for i in range(50)]
            def work(k):
                for i in range(200):
                    heapq.heappush(h, Key(i))
                    heapq.heappop(h)
            try:
                at_once(work)
            except AssertionError as e:
                # (A comparison in Python may find the heap changed.)
                assert "RuntimeError" in str(e) or "IndexError" in str(e), e
            print("done")
            """)

    def test_counters(self):
        self.check("""
            import itertools
            from fractions import Fraction
            for start, step in ((0, 1), (2 ** 63 - 900, 1), (5, 3),
                                (0.5, 0.25), (Fraction(1, 2), 1)):
                c = itertools.count(start, step)
                got = at_once(lambda k: [next(c) for _ in range(300)])
                got = [v for vs in got for v in vs]
                want = itertools.islice(itertools.count(start, step), 1800)
                assert sorted(got) == list(want), (start, step)
            print("done")
            """)

    def test_a_csv_reader(self):
        self.check("""
            import csv
            for end in ("x", '"a,b"'):
                r = csv.reader([f"{i},{end}" for i in range(1800)])
                def work(k):
                    got = []
                    while (row := next(r, None)) is not None:
                        got.append(row)
                    return got
                got = [row for rows in at_once(work) for row in rows]
                assert len(got) == 1800, len(got)
                assert {row[0] for row in got} == set(map(str, range(1800)))
                assert {row[1] for row in got} == {end.strip('"')}
            # A reader that its own source steps still says so.
            class Source:
                n = 0
                def __iter__(self):
                    return self
                def __next__(self):
                    self.n += 1
                    if self.n == 1:
                        next(r)
                    if self.n > 3:
                        raise StopIteration
                    return "a,b"
            r = csv.reader(Source())
            try:
                next(r)
            except csv.Error as e:
                assert "already advanced" in str(e), e
            print("done")
            """)

    def test_a_tokenizer(self):
        self.check("""
            import io, tokenize
            src = "".join(f"x{i} = (y + {i})\\n" for i in range(300))
            def tokens():
                return tokenize._tokenize.TokenizerIter(
                    io.StringIO(src).readline, extra_tokens=True)
            want = sorted(tokens())
            it = tokens()
            def work(k):
                got = []
                while (t := next(it, None)) is not None:
                    got.append(t)
                return got
            assert sorted(t for ts in at_once(work) for t in ts) == want
            print("done")
            """)

    def test_a_function_gets_its_dict(self):
        self.check("""
            for _ in range(200):
                def f():
                    pass
                at_once(lambda k: f.__dict__.update({k: k}), 4)
                assert sorted(f.__dict__) == [0, 1, 2, 3], f.__dict__
                def g():
                    pass
                at_once(lambda k: setattr(g, f"a{k}", k), 4)
                assert sorted(vars(g).values()) == [0, 1, 2, 3], vars(g)
            print("done")
            """)

    @unittest.skipUnless(os.name == "posix", "user and group databases")
    def test_users_and_groups(self):
        self.check("""
            import grp, pwd
            users = pwd.getpwall()[:20]
            groups = grp.getgrall()[:20]
            def work(k):
                for _ in range(5):
                    for u in users:
                        assert pwd.getpwuid(u.pw_uid).pw_uid == u.pw_uid
                        assert pwd.getpwnam(u.pw_name).pw_name == u.pw_name
                    for g in groups:
                        assert grp.getgrgid(g.gr_gid).gr_gid == g.gr_gid
                        assert grp.getgrnam(g.gr_name).gr_name == g.gr_name
            at_once(work)
            print("done")
            """)


if __name__ == "__main__":
    unittest.main()
