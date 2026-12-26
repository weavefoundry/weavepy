"""Long-lived generator stages whose bodies call builtins.

A stage of a pipeline is one generator object resumed for every item, so
its first resumes run before its body is compiled and the rest after.
Each check here runs one such object (or a chain of them) long enough to
cross that point and the interpreter's periodic stops, looks at the
generators from outside along the way, and compares every item with a
model.
"""

import gc
import itertools
import sys
import unittest

N = 6000


def lines(n):
    for i in range(n):
        yield "%d,%s,%d" % (i, "ab"[i % 2], i % 97)


def parse(it):
    for line in it:
        a, b, c = line.split(",")
        yield int(a), b, int(c)


def keep(it):
    for r in it:
        if r[2] % 3:
            yield r


def lengths(it):
    for s in it:
        yield len(s), s[0], s.upper()


def model(n):
    return [(i, "ab"[i % 2], i % 97) for i in range(n) if (i % 97) % 3]


class PipelineTests(unittest.TestCase):
    def test_three_stages(self):
        self.assertEqual(list(keep(parse(lines(N)))), model(N))

    def test_three_stages_in_a_loop(self):
        def run(n):
            out = []
            for r in keep(parse(lines(n))):
                out.append(r)
            return out

        self.assertEqual(run(N), model(N))

    def test_stage_with_one_call(self):
        def run(n):
            words = ["w%d" % i for i in range(n)]
            t = 0
            for size, first, up in lengths(words):
                t += size + (first == "w") + (up[0] == "W")
            return t

        want = sum(len("w%d" % i) + 2 for i in range(N))
        self.assertEqual(run(N), want)

    def test_groupby_over_stages(self):
        def run(n):
            t = 0
            rows = keep(parse(lines(n)))
            for k, grp in itertools.groupby(rows, key=lambda r: r[0] // 100):
                t += sum(r[2] for r in grp) + k
            return t

        want = 0
        for k, grp in itertools.groupby(model(N), key=lambda r: r[0] // 100):
            want += sum(r[2] for r in grp) + k
        self.assertEqual(run(N), want)

    def test_many_short_pipelines(self):
        def run(reps):
            t = 0
            for rep in range(reps):
                for a, b, c in keep(parse(lines(9))):
                    t += a + c + (b == "a")
            return t

        one = sum(a + c + (b == "a") for a, b, c in model(9))
        self.assertEqual(run(900), 900 * one)

    def test_two_consumers_take_turns(self):
        stage = parse(lines(N))
        got = []

        def relay(it, n):
            for k, r in enumerate(it):
                yield r
                if k + 1 == n:
                    return

        while True:
            took = list(relay(stage, 7))
            got.extend(took)
            for r in stage:
                got.append(r)
                break
            if len(took) < 7:
                break
        want = [(i, "ab"[i % 2], i % 97) for i in range(N)]
        self.assertEqual(got, want)


class LookedAtTests(unittest.TestCase):
    def test_gi_frame_between_steps(self):
        stage = parse(lines(N))
        outer = keep(stage)
        seen = []
        for k, r in enumerate(outer):
            if k % 500 == 0:
                f = stage.gi_frame
                seen.append((f.f_code.co_name, f.f_locals["a"],
                             outer.gi_frame.f_locals["r"] == r,
                             stage.gi_running, outer.gi_running))
        rows = model(N)
        want = [("parse", str(rows[k][0]), True, False, False)
                for k in range(0, len(rows), 500)]
        self.assertEqual(seen, want)

    def test_collections_between_steps(self):
        def run(n):
            out = []
            for k, r in enumerate(keep(parse(lines(n)))):
                if k % 400 == 0:
                    gc.collect()
                out.append(r)
            return out

        self.assertEqual(run(N), model(N))

    def test_frames_seen_from_a_callee(self):
        names = []

        def peek(x):
            if x % 700 == 0:
                f = sys._getframe(1)
                names.append((f.f_code.co_name, f.f_back.f_code.co_name,
                              f.f_locals["line"]))
            return x

        def stage(it):
            for line in it:
                yield peek(int(line.split(",")[0])) + len(line)

        def run(n):
            t = 0
            for v in stage(lines(n)):
                t += v
            return t

        want = sum(len(s) + int(s.split(",")[0]) for s in lines(N))
        self.assertEqual(run(N), want)
        self.assertTrue(names)
        for inner, outer, line in names:
            self.assertEqual((inner, outer), ("stage", "run"))
            self.assertEqual(int(line.split(",")[0]) % 700, 0)

    def test_referrers_and_locals_snapshot(self):
        stage = parse(lines(300))
        for k, r in enumerate(stage):
            if k == 150:
                snap = dict(stage.gi_frame.f_locals)
                self.assertEqual(snap["a"], "150")
                self.assertEqual(snap["c"], str(150 % 97))
        self.assertIsNone(stage.gi_frame)


class EndingTests(unittest.TestCase):
    def test_error_in_a_stage(self):
        def bad(n):
            for i in range(n):
                yield "%d,x,%s" % (i, "7" if i != n - 5 else "seven")

        def run(n):
            out = []
            stage = parse(bad(n))
            try:
                for r in stage:
                    out.append(r[0])
            except ValueError as e:
                tb = e.__traceback__
                names = []
                while tb is not None:
                    names.append(tb.tb_frame.f_code.co_name)
                    tb = tb.tb_next
                return out, names, list(stage)

        out, names, rest = run(2000)
        self.assertEqual(out, list(range(1995)))
        self.assertEqual(names, ["run", "parse"])
        self.assertEqual(rest, [])

    def test_close_runs_finally(self):
        log = []

        def source(n):
            try:
                for i in range(n):
                    yield str(i)
            finally:
                log.append("source")

        def stage(it):
            try:
                for s in it:
                    yield int(s) + len(s)
            finally:
                log.append("stage")

        def run(n, stop):
            src = source(n)
            st = stage(src)
            t = 0
            for v in st:
                t += v
                if v >= stop:
                    break
            st.close()
            src.close()
            return t

        self.assertEqual(run(5000, 3004),
                         sum(i + len(str(i)) for i in range(3001)))
        self.assertEqual(log, ["stage", "source"])

    def test_throw_into_a_warm_stage(self):
        def stage(it):
            for s in it:
                try:
                    yield len(s)
                except KeyError:
                    yield -1

        def run(n):
            st = stage("x" * (i % 5) for i in range(n))
            out = []
            for k, v in enumerate(st):
                out.append(v)
                if k % 1000 == 999:
                    out.append(st.throw(KeyError))
            return out

        got = run(4000)
        want = []
        for k in range(4000):
            want.append(k % 5)
            if k % 1000 == 999:
                want.append(-1)
        self.assertEqual(got, want)

    def test_send_into_a_warm_stage(self):
        def stage():
            total = 0
            while True:
                s = yield total
                if s is None:
                    return
                total += len(s) + int(s)

        def run(n):
            st = stage()
            next(st)
            last = 0
            for i in range(n):
                last = st.send(str(i))
            return last

        self.assertEqual(run(N), sum(len(str(i)) + i for i in range(N)))

    def test_deep_chain_of_stages(self):
        def stage(it):
            for x in it:
                yield abs(x) + 1

        def run(depth, n):
            it = iter(range(n))
            for _ in range(depth):
                it = stage(it)
            return sum(it)

        self.assertEqual(run(40, 600), sum(range(600)) + 40 * 600)


if __name__ == "__main__":
    unittest.main()
