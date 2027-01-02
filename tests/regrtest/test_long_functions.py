"""Functions and modules with very many of one thing: loops, handlers,
annotations, lambdas, closures, and keywords. Each compiles to the code
that a short one has, and a function whose loops leave compiled code in the
middle goes on where it was."""

import asyncio
import sys
import unittest

ROUNDS = 40


def make(source, name="f", **names):
    exec(compile(source, "<long>", "exec"), names)
    return names[name]


class ManyLoops(unittest.TestCase):
    def test_ranges(self):
        n = 1500
        lines = ["def f():", " t = 0"]
        for k in range(n):
            lines.append(f" for i in range({k % 4}): t += i")
        f = make("\n".join(lines + [" return t"]))
        want = sum(sum(range(k % 4)) for k in range(n))
        for _ in range(ROUNDS):
            self.assertEqual(f(), want)

    def test_kinds(self):
        n = 120
        lines = ["def f(xs, ys):", " t = 0"]
        for k in range(n):
            lines += [
                f" for i in range({k}, 0, -3): t += i",
                " for x in xs: t += x",
                " for j, y in enumerate(ys): t += j * y",
                " for x, y in zip(xs, ys): t += x - y",
                f" t += sum([x + {k} for x in xs])",
                " for a in (1, 2, 3): t += a",
            ]
        f = make("\n".join(lines + [" return t"]))
        xs, ys = [1, 2, 3], [4, 5, 6, 7]
        want = 0
        for k in range(n):
            want += sum(range(k, 0, -3)) + 6 + sum(j * y for j, y in enumerate(ys))
            want += -9 + 6 + 3 * k + 6
        for _ in range(ROUNDS):
            self.assertEqual(f(xs, ys), want)

    def test_leaving_in_the_middle(self):
        # A value of another type in the middle of nested loops: compiled
        # code hands over to the interpreter with the loops running there,
        # and those before and after them, as they were.
        lines = ["def f(xs, seen):", " t = 0"]
        for k in range(12):
            lines += [
                f" for a in range({k}, {k} + 6, 2):",
                "  for j, x in enumerate(xs):",
                "   for b in range(3):",
                "    t = t + x",
                "    seen.append((a, j, b))",
                "  t = t - a",
            ]
        f = make("\n".join(lines + [" return t"]))
        order = [
            (a, j, b)
            for k in range(12)
            for a in range(k, k + 6, 2)
            for j in range(4)
            for b in range(3)
        ]
        taken = sum(a for k in range(12) for a in range(k, k + 6, 2))
        for r in range(ROUNDS):
            xs = [1, 2, 3, 4]
            if r % 5 == 4:
                xs[r % 4] = 0.5
            if r % 7 == 6:
                xs[r % 3] = 1 << 80
            seen = []
            self.assertEqual(f(xs, seen), sum(xs) * 3 * 36 - taken)
            self.assertEqual(seen, order)

    def test_a_raise_in_the_middle(self):
        lines = ["def f(xs, stop):", " at = []"]
        for k in range(20):
            lines += [
                " try:",
                f"  for i in range({k}, {k} + 5):",
                "   for x in xs:",
                "    if i == stop and x == 3: raise KeyError(i)",
                "    t = i * x",
                "   at.append(t)",
                " except KeyError as e:",
                "  at.append((i, x, e.args[0]))",
            ]
        f = make("\n".join(lines + [" return at"]))
        xs = [1, 2, 3, 4]
        for stop in range(-1, 26):
            want = []
            for k in range(20):
                for i in range(k, k + 5):
                    if i == stop:
                        want.append((i, 3, i))
                        break
                    want.append(i * 4)
            for _ in range(4):
                self.assertEqual(f(xs, stop), want)

    def test_yields_in_the_middle(self):
        lines = ["def f(xs):"]
        for k in range(15):
            lines += [
                f" for i in range({k}, {k} + 3):",
                "  for x in xs:",
                "   yield i, x",
            ]
        f = make("\n".join(lines))
        want = [(i, x) for k in range(15) for i in range(k, k + 3) for x in "ab"]
        for _ in range(ROUNDS):
            self.assertEqual(list(f(["a", "b"])), want)

    def test_locals_while_loops_run(self):
        # A frame's locals are read in the middle of compiled loops.
        lines = ["def f(look):", " out = []"]
        for k in range(10):
            lines += [
                f" for i{k} in range(4):",
                f"  for j{k} in range({k}, {k} + 2):",
                f"   out.append(look('i{k}', 'j{k}'))",
            ]
        f = make("\n".join(lines + [" return out"]))

        def look(a, b):
            names = sys._getframe(1).f_locals
            return names[a], names[b]

        want = [(i, j) for k in range(10) for i in range(4) for j in (k, k + 1)]
        for _ in range(ROUNDS):
            self.assertEqual(f(look), want)

    def test_a_local_that_only_some_loops_bind(self):
        lines = ["def f(n):", " t = 0"]
        for k in range(8):
            lines += [f" for i in range(n):", f"  v{k} = i", f"  t += v{k}"]
        lines += [" return t, v0, v7"]
        f = make("\n".join(lines))
        for _ in range(ROUNDS):
            self.assertEqual(f(5), (80, 4, 4))
        with self.assertRaises(UnboundLocalError):
            f(0)


class ManyOfOneName(unittest.TestCase):
    def test_functions_of_one_name(self):
        n = 400
        source = "L = []\n" + "".join(
            f"def g(a: int = {i % 3}) -> str: return a + {i % 5}\nL.append(g)\n"
            for i in range(n)
        )
        made = make(source, "L")
        for i, g in enumerate(made):
            self.assertEqual(g(), i % 3 + i % 5)
            self.assertEqual(g.__code__.co_firstlineno, 2 * i + 2)
        self.assertEqual(len({id(g.__code__) for g in made}), n)

    def test_annotations(self):
        n = 300
        source = "".join(f"def f{i}(a: 'x{i}', b: int): pass\n" for i in range(n))
        names = {}
        exec(source, names)
        for i in range(n):
            f = names[f"f{i}"]
            self.assertEqual(f.__annotations__, {"a": f"x{i}", "b": int})

    def test_lambdas_on_one_line(self):
        n = 400
        source = "L = [" + ", ".join(f"lambda x: x + {i % 7}" for i in range(n)) + "]"
        made = make(source, "L")
        self.assertEqual([g(1) for g in made], [1 + i % 7 for i in range(n)])
        # Each says where it is.
        places = {tuple(g.__code__.co_positions())[-1] for g in made}
        self.assertEqual(len(places), n)

    def test_equal_functions_at_one_place(self):
        # Compiled twice from one source, as a `finally` clause's are.
        f = make(
            "def f(x):\n"
            " try:\n"
            "  if x: return 1\n"
            " finally:\n"
            "  L.append(lambda: x)\n",
            L=(made := []),
        )
        f(0), f(1)
        self.assertEqual([g() for g in made], [0, 1])
        code = [k for k in f.__code__.co_consts if hasattr(k, "co_code")]
        self.assertEqual(len(code), 1)


class ManyHandlers(unittest.TestCase):
    def test_try(self):
        n = 300
        lines = ["def f(bad):", " out = 0"]
        for k in range(n):
            lines += [
                " try:",
                f"  if {k} in bad: raise ValueError({k})",
                "  out += 1",
                " except ValueError as e: out += 1000 * e.args[0]",
            ]
        f = make("\n".join(lines + [" return out"]))
        for _ in range(5):
            self.assertEqual(f(()), n)
            self.assertEqual(f((7, 250)), n - 2 + 257000)

    def test_with(self):
        class W:
            n = 0

            def __enter__(self):
                self.n += 1

            def __exit__(self, *a):
                self.n += 100
                return True

        n = 300
        lines = ["def f(w, bad):"]
        for k in range(n):
            lines.append(f" with w:\n  if {k} == bad: 1 / 0\n  w.n += 10")
        f = make("\n".join(lines))
        for bad, less in ((-1, 0), (5, 10), (299, 10)):
            w = W()
            f(w, bad)
            self.assertEqual(w.n, 111 * n - less)

    def test_awaits(self):
        n = 300

        async def value(i):
            if i % 100 == 0:
                await asyncio.sleep(0)
            return i

        body = "".join(f" t += await value({i})\n" for i in range(n))
        f = make("async def f():\n t = 0\n" + body + " return t\n", value=value)
        self.assertEqual(asyncio.run(f()), n * (n - 1) // 2)

    def test_async_for(self):
        async def numbers(n):
            for i in range(n):
                yield i

        body = " async for i in numbers(4): t += i\n" * 100
        f = make("async def f():\n t = 0\n" + body + " return t\n", numbers=numbers)
        self.assertEqual(asyncio.run(f()), 600)

    def test_generators_that_close(self):
        n = 100
        lines = ["def f(log):"]
        for k in range(n):
            lines.append(f" try: yield {k}\n finally: log.append({k})")
        f = make("\n".join(lines))
        for stop in (1, 50, 100):
            log = []
            g = f(log)
            self.assertEqual([next(g) for _ in range(stop)], list(range(stop)))
            g.close()
            self.assertEqual(log, list(range(stop)))


class LoopsAndLocals(unittest.TestCase):
    """What a loop leaves in the locals, wherever the function goes on."""

    N = 30

    def body(self, loop):
        return make(
            "def f(q, log, stop=None):\n t = 0\n u = 1.5\n"
            + "".join(loop.format(k=k, p=max(k - 1, 0)) for k in range(self.N))
            + " return t, u, [v for k, v in sorted(locals().items())"
            " if k[0] == 'v']\n"
        )

    def test_values(self):
        f = self.body(
            " v{k} = {k}\n"
            " for i in q:\n"
            "  v{k} += i\n"
            "  for j in range(i): t += j + v{p}\n"
            "  u += 0.5\n"
        )
        for q in ([], [1], [3, 1, 2]):
            want_t = 0
            s = sum(q)
            seen = []
            for k in range(self.N):
                for at, i in enumerate(q):
                    v = seen[-1] if k else sum(q[: at + 1])
                    want_t += sum(range(i)) + i * v
                seen.append(k + s)
            want = (want_t, 1.5 + 0.5 * len(q) * self.N,
                    [seen[int(k)] for k in sorted(map(str, range(self.N)))])
            for _ in range(120):
                self.assertEqual(f(q, None), want)

    def test_exits_midway(self):
        # Another kind of value halfway, and an error: the interpreter goes
        # on with every local as it is.
        f = self.body(
            " v{k} = t\n"
            " while v{k} < t + 3:\n"
            "  v{k} += 1\n"
            "  if stop == {k}: log.append((v{p}, v{k}, t, u)); q = q + ['x']; stop = None\n"
            " t += v{k} - v{p}\n"
            " for i in q: u += 0.25; t += len(q) * i\n"
        )

        def slow(q, log, stop):
            t, u, v = 0, 1.5, []
            for k in range(self.N):
                v.append(t)
                while v[k] < t + 3:
                    v[k] += 1
                    if stop == k:
                        log.append((v[max(k - 1, 0)], v[k], t, u))
                        q = q + ["x"]
                        stop = None
                t += v[k] - v[max(k - 1, 0)]
                for i in q:
                    u += 0.25
                    t += len(q) * i
            return t, u, [v[int(k)] for k in sorted(map(str, range(self.N)))]

        want = slow([0, 1], [], None)
        for turn in range(200):
            self.assertEqual(f([0, 1], []), want)
            if turn > 60:
                stop = turn % self.N
                mine, other = [], []
                self.assertRaises(TypeError, f, [0, 1], mine, stop)
                self.assertRaises(TypeError, slow, [0, 1], other, stop)
                self.assertEqual(mine, other)

    def test_unset_locals(self):
        f = make(
            "def f(q, want):\n t = 0\n"
            + "".join(
                f" for i in q:\n  w{k} = i + {k}\n  t += w{k}\n"
                f" if want == {k}: return w{k}\n"
                for k in range(self.N)
            )
            + " return t\n"
        )
        total = sum(i + k for i in (1, 2) for k in range(self.N))
        for turn in range(200):
            self.assertEqual(f([1, 2], -1), total)
            self.assertEqual(f([], -1), 0)
            k = turn % self.N
            self.assertEqual(f([1, 2], k), 2 + k)
            with self.assertRaisesRegex(UnboundLocalError, f"'w{k}'"):
                f([], k)

    def test_loops_in_loops(self):
        f = make(
            "def f(n, q):\n t = 0\n"
            + "".join(
                f" for a{k} in range(n):\n"
                f"  for b{k} in q:\n"
                f"   c{k} = a{k} * b{k}\n"
                f"   if c{k} == 6: break\n"
                f"   t += c{k}\n"
                f"  else: t += 100\n"
                f" t += a{k} - b{k}\n"
                for k in range(self.N)
            )
            + " return t\n"
        )

        def one(n, q):
            t = 0
            for a in range(n):
                for b in q:
                    if a * b == 6:
                        break
                    t += a * b
                else:
                    t += 100
            return t + a - b

        for n in (1, 3, 5) * 60:
            for q in ([2], [1, 2, 3]):
                self.assertEqual(f(n, q), one(n, q) * self.N)


class ManyNames(unittest.TestCase):
    def test_closure(self):
        n = 600
        lines = ["def f(a, b):"]
        lines += [f" v{k} = {k}" for k in range(n)]
        names = ", ".join(f"v{k}" for k in range(n))
        lines += [f" def g(): return a, [{names}], b", " return g"]
        f = make("\n".join(lines))
        self.assertEqual(f("a", "b")(), ("a", list(range(n)), "b"))
        code = f.__code__
        self.assertEqual(code.co_cellvars, ("a", "b") + tuple(
            sorted((f"v{k}" for k in range(n)), key=code.co_cellvars.index)))

    def test_globals(self):
        n = 500
        names = ", ".join(f"g{k}" for k in range(n))
        body = "".join(f" g{k} = {k}\n" for k in range(n))
        space = {}
        exec(f"def f():\n global {names}\n{body}", space)
        space["f"]()
        self.assertEqual([space[f"g{k}"] for k in range(n)], list(range(n)))
        for more, text in (
            (" g3 = 1\n global g3\n", "name 'g3' is assigned to before global"),
            (" print(g4)\n global g4\n", "name 'g4' is used prior to global"),
        ):
            with self.assertRaisesRegex(SyntaxError, text):
                compile(f"def f():\n{more}", "<long>", "exec")
        with self.assertRaisesRegex(SyntaxError, "name 'a' is nonlocal and global"):
            compile(
                "def f():\n a = 1\n def g():\n  nonlocal a\n  global a\n",
                "<long>",
                "exec",
            )

    def test_keywords(self):
        n = 300
        body = "".join(f" out.update(g(k{i}={i}, same={i}))\n" for i in range(n))
        f = make(f"def f():\n out = {{}}\n{body} return out\n", g=lambda **k: k)
        want = {f"k{i}": i for i in range(n)} | {"same": n - 1}
        self.assertEqual(f(), want)


if __name__ == "__main__":
    unittest.main()
