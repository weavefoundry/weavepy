"""A loop's variable holds what a call returned, turn after turn: each
object lives exactly as long as the program can reach it."""

import gc
import sys
import unittest
import weakref

N = 3000


class V:
    def __init__(self, x, y=0):
        self.x = x
        self.y = y


class Slotted:
    __slots__ = ("x", "y")

    def __init__(self, x, y=0):
        self.x = x
        self.y = y


class Counted:
    live = 0
    peak = 0
    log = []

    def __init__(self, x):
        self.x = x
        Counted.live += 1
        Counted.peak = max(Counted.peak, Counted.live)

    def __del__(self):
        Counted.live -= 1


class Weak:
    def __init__(self, x):
        self.x = x


def make(x):
    return V(x, x + 1)


def maybe(x):
    if x % 3:
        return V(x)
    return None


def collect():
    for _ in range(3):
        gc.collect()


class LoopVariableResults(unittest.TestCase):
    def setUp(self):
        Counted.live = Counted.peak = 0
        Counted.log = []

    def test_plain(self):
        for cls in (V, Slotted):
            def run(n):
                total = 0
                for i in range(n):
                    v = cls(i, i + 1)
                    total += v.x + v.y
                return total, v.x, v.y
            self.assertEqual(run(N), (N * N, N - 1, N))

    def test_global_class(self):
        def run(n):
            total = 0
            for i in range(n):
                v = V(i, 2)
                total += v.x * v.y
            return total
        self.assertEqual(run(N), N * (N - 1))

    def test_function_result(self):
        def run(n):
            total = 0
            for i in range(n):
                v = make(i)
                total += v.y - v.x
            return total
        self.assertEqual(run(N), N)

    def test_previous_value(self):
        def run(n):
            prev = V(-1)
            bad = 0
            for i in range(n):
                v = V(i)
                if prev.x != i - 1 or prev is v:
                    bad += 1
                prev = v
            return bad, prev.x
        self.assertEqual(run(N), (0, N - 1))

    def test_swap(self):
        def run(n):
            a = V(0)
            b = V(1)
            for i in range(2, n):
                a, b = b, V(i)
                if a.x != i - 1 or b.x != i:
                    return i
            return a.x, b.x
        self.assertEqual(run(N), (N - 2, N - 1))

    def test_two_variables(self):
        def run(n):
            total = 0
            for i in range(n):
                a = V(i)
                b = V(i + 1)
                a, b = b, a
                total += a.x - b.x
                c = a
                a = V(0)
                total += c.x - i - 1 + a.x
            return total
        self.assertEqual(run(N), N)

    def test_made_from_the_last(self):
        def run(n):
            v = V(0, 1)
            for i in range(n):
                v = V(v.y, v.x + v.y if v.y < 1000 else 1)
            return v.x, v.y
        x, y = 0, 1
        for i in range(N):
            x, y = y, (x + y if y < 1000 else 1)
        self.assertEqual(run(N), (x, y))

    def test_holds_the_last(self):
        def run(n):
            v = None
            for i in range(n):
                v = V(i, v)
            return v
        v = run(N)
        for i in reversed(range(N)):
            self.assertEqual(v.x, i)
            v = v.y
        self.assertIsNone(v)

    def test_kept_in_a_list(self):
        def run(n):
            out = []
            for i in range(n):
                v = V(i)
                if i % 7 == 0:
                    out.append(v)
            return out
        out = run(N)
        self.assertEqual([v.x for v in out], list(range(0, N, 7)))
        self.assertEqual(len(set(map(id, out))), len(out))

    def test_kept_in_a_field(self):
        def run(n):
            box = V(None)
            for i in range(n):
                v = V(i)
                box.x = v
                v = V(-i)
                if box.x.x != i or v.x != -i:
                    return i
            return "ok"
        self.assertEqual(run(N), "ok")

    def test_none_results(self):
        def run(n):
            nones = total = 0
            for i in range(n):
                v = maybe(i)
                if v is None:
                    nones += 1
                else:
                    total += v.x
            return nones, total, v
        nones, total, v = run(N)
        self.assertEqual(nones, N // 3)
        self.assertEqual(total, sum(i for i in range(N) if i % 3))
        self.assertEqual(v.x, N - 1)

    def test_none_releases(self):
        def pick(i, cls):
            return cls(i) if i % 2 else None

        def run(n):
            most = 0
            for i in range(n):
                v = pick(i, Counted)
                if v is None and Counted.live > most:
                    most = Counted.live
            return most
        self.assertEqual(run(N), 0)
        self.assertEqual(Counted.live, 0)

    def test_finalizers_run_in_the_loop(self):
        def run(n):
            for i in range(n):
                v = Counted(i)
            return v.x
        self.assertEqual(run(N), N - 1)
        self.assertEqual(Counted.live, 0)
        self.assertEqual(Counted.peak, 2)

    def test_finalizer_added_in_the_loop(self):
        class Late:
            def __init__(self, x):
                self.x = x
        seen = []

        def run(n):
            for i in range(n):
                v = Late(i)
                if i == n - 5:
                    Late.__del__ = lambda self: seen.append(self.x)
            return v.x
        self.assertEqual(run(N), N - 1)
        self.assertEqual(seen[-3:], [N - 3, N - 2, N - 1])
        self.assertLessEqual(len(seen), 6)

    def test_weak_references(self):
        def run(n):
            dead = 0
            r = None
            for i in range(n):
                v = Weak(i)
                if r is not None and r() is None:
                    dead += 1
                r = weakref.ref(v)
            return dead, r() is v
        dead, last = run(N)
        self.assertTrue(last)
        # (Where compiled code takes over in the middle of a loop, the
        # value from before may outlive its variable by a turn.)
        self.assertGreater(dead, N - 50)

    def test_weak_callback_order(self):
        seen = []

        def run(n):
            refs = []
            for i in range(n):
                v = Weak(i)
                refs.append(weakref.ref(v, lambda r, i=i: seen.append(i)))
            return refs
        refs = run(300)
        self.assertEqual(seen, list(range(300)))
        self.assertTrue(all(r() is None for r in refs))

    def test_reference_counts(self):
        def run(n):
            low, high = 100, 0
            for i in range(n):
                v = V(i)
                c = sys.getrefcount(v)
                low = min(low, c)
                high = max(high, c)
            return high - low
        self.assertLessEqual(run(N), 1)

    def test_values_die(self):
        class Big:
            pass
        refs = []

        def run(n):
            for i in range(n):
                b = Big()
                if i % 100 == 0:
                    refs.append(weakref.ref(b))
                v = V(b)
            return v
        last = run(N)
        del last
        self.assertEqual([r() for r in refs], [None] * len(refs))

    def test_cycles(self):
        refs = []

        def run(n):
            for i in range(n):
                v = Weak(i)
                v.x = v
                if i % 50 == 0:
                    refs.append(weakref.ref(v))
        run(N)
        collect()
        self.assertEqual([r() for r in refs], [None] * len(refs))

    def test_walrus(self):
        def run(n):
            i = total = 0
            while (v := make(i)).x < n:
                total += v.y
                i += 1
            return total, v.x
        self.assertEqual(run(N), (N * (N + 1) // 2, N))

    def test_deleted_in_the_loop(self):
        def run(n):
            for i in range(n):
                v = V(i)
                x = v.x
                del v
                if x != i:
                    return i
            try:
                v
            except UnboundLocalError:
                return "unbound"
        self.assertEqual(run(N), "unbound")

    def test_break_and_after(self):
        def run(n):
            for i in range(n):
                v = V(i)
                w = v
                if i == n - 10:
                    break
                v = V(-1)
            return v is w, v.x
        self.assertEqual(run(N), (True, N - 10))

    def test_exception_in_the_loop(self):
        def fail(i):
            if i % 100 == 99:
                raise ValueError(i)
            return V(i)

        def run(n):
            caught = 0
            v = V(-1)
            for i in range(n):
                try:
                    v = fail(i)
                except ValueError as e:
                    caught += 1
                    if v.x != i - 1:
                        return i, v.x
                    v = V(e.args[0])
            return caught, v.x
        self.assertEqual(run(N), (N // 100, N - 1))

    def test_class_changes_in_the_loop(self):
        class A:
            def __init__(self, x):
                self.x = x

        class B:
            def __init__(self, x):
                self.y = 0
                self.x = x * 2

        def run(n):
            cls = A
            total = 0
            for i in range(n):
                if i == n - 100:
                    cls = B
                v = cls(i)
                total += v.x
            return total
        self.assertEqual(
            run(N), sum(range(N - 100)) + 2 * sum(range(N - 100, N)))

    def test_many_types(self):
        def pick(i):
            k = i % 5
            if k == 0:
                return V(i)
            if k == 1:
                return [i]
            if k == 2:
                return "s%d" % i
            if k == 3:
                return (i, i)
            return None

        def run(n):
            sizes = 0
            for i in range(n):
                v = pick(i)
                if isinstance(v, (list, tuple)):
                    sizes += v[0]
                elif isinstance(v, str):
                    sizes += int(v[1:])
                elif v is not None:
                    sizes += v.x
            return sizes
        self.assertEqual(run(N), sum(i for i in range(N) if i % 5 != 4))

    def test_nested_loops(self):
        def run(n):
            total = 0
            for i in range(n):
                outer = V(i)
                for j in range(4):
                    inner = V(j, outer)
                    total += inner.x + inner.y.x
                total += outer.x
            return total
        self.assertEqual(run(N // 4), sum(5 * i + 6 for i in range(N // 4)))

    def test_generator_loop(self):
        def gen(n):
            for i in range(n):
                v = V(i)
                yield v
                if v.x != i:
                    raise AssertionError(i)
        self.assertEqual(sum(v.x for v in gen(N)), N * (N - 1) // 2)
        kept = list(gen(N))
        self.assertEqual([v.x for v in kept], list(range(N)))

    def test_locals_of_the_loop(self):
        def run(n):
            for i in range(n):
                v = V(i)
                if i == n - 1:
                    d = dict(locals())
                    v = V(-1)
                    return d["v"].x, v.x
        self.assertEqual(run(N), (N - 1, -1))

    def test_closure_keeps_it(self):
        def run(n):
            out = []
            for i in range(n):
                v = V(i)
                if i % 500 == 0:
                    out.append(lambda v=v: v.x)
            return [f() for f in out]
        self.assertEqual(run(N), list(range(0, N, 500)))


if __name__ == "__main__":
    unittest.main()
