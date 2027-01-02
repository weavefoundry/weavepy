"""Module-level loops in a long script body, which compile without waiting
for tier 2 (it takes no loop that reads and stores names), and the loops
of a long function run once, which the frame JIT takes once tier 2 has
rejected their entry."""
import sys
import unittest
import subprocess
import textwrap

BODY = textwrap.dedent('''
    import sys
    n = int(sys.argv[1])
    case = sys.argv[2]
    out = None
    if case == "for":
        total = 0
        for i in range(n):
            total += i * 2
        out = total
    elif case == "while":
        i = 0
        total = 0
        while i < n:
            total += i
            i += 1
        out = total
    elif case == "if":
        c0 = c1 = c2 = 0
        for i in range(n):
            r = i % 3
            if r == 0: c0 += 1
            elif r == 1: c1 += 1
            else: c2 += 1
        out = (c0, c1, c2)
    elif case == "try":
        d = {1: 2}
        miss = 0
        for i in range(n):
            try:
                d[i & 1]
            except KeyError:
                miss += 1
        out = miss
    elif case == "nested":
        pairs = [(1, 2), (3, 4), (5, 6)]
        total = 0
        for i in range(n // 3):
            for a, b in pairs:
                total += a * b
        out = total
    elif case == "comp":
        acc = 0
        for i in range(n // 5):
            ys = [j * 2 for j in range(5)]
            acc += ys[-1] + len(ys)
        out = acc
    elif case == "del":
        for i in range(n):
            tmp = i
            del tmp
        out = "tmp" in globals()
    elif case == "class":
        class K:
            total = 0
            for i in range(n):
                total += i
            del i
        out = K.total
    elif case == "raise":
        try:
            for i in range(n):
                if i == n - 1:
                    raise ValueError(i)
        except ValueError as e:
            out = e.args[0]
    elif case == "globals":
        g = globals()
        for i in range(n):
            g["dyn"] = i
            seen = dyn
        out = seen
    print(repr(out))
''')


def expected(n, case):
    if case == "for":
        return sum(i * 2 for i in range(n))
    if case == "while":
        return sum(range(n))
    if case == "if":
        return ((n + 2) // 3, (n + 1) // 3, n // 3)
    if case == "try":
        return (n + 1) // 2
    if case == "nested":
        return (n // 3) * 44
    if case == "comp":
        return (n // 5) * 13
    if case == "del":
        return False
    if case == "class":
        return sum(range(n))
    if case == "raise":
        return n - 1
    if case == "globals":
        return n - 1


class ModuleLoopTests(unittest.TestCase):
    def test_module_level_loops(self):
        for case in ("for", "while", "if", "try", "nested", "comp", "del",
                     "class", "raise", "globals"):
            for n in (10, 30000):
                with self.subTest(case=case, n=n):
                    r = subprocess.run([sys.executable, "-c", BODY, str(n), case],
                                       capture_output=True, text=True)
                    self.assertEqual(r.returncode, 0, r.stderr)
                    self.assertEqual(r.stdout.strip(), repr(expected(n, case)))

    def test_exec_namespace_loop(self):
        src = "total = 0\nfor i in range(n):\n    total += i\n"
        for _ in range(3):
            ns = {"n": 20000}
            exec(src, ns)
            self.assertEqual(ns["total"], sum(range(20000)))
            self.assertEqual(ns["i"], 19999)

    def test_exec_with_mapping_locals(self):
        class Log(dict):
            sets = 0

            def __setitem__(self, k, v):
                Log.sets += 1
                dict.__setitem__(self, k, v)

        code = compile("for i in range(n):\n    t = i\n", "<s>", "exec")
        loc = Log()
        exec(code, {"n": 5000}, loc)
        self.assertEqual(loc["t"], 4999)
        self.assertEqual(Log.sets, 10000)


def long_main(case, n):
    """Many loops in one body, one of them run per call."""
    out = None
    if case == "sum":
        total = 0
        for i in range(n):
            total += i * 2
        out = total
    elif case == "append":
        xs = []
        for i in range(n):
            xs.append(i)
        out = (len(xs), xs[-1])
    elif case == "dict":
        d = {}
        for i in range(n):
            d[i & 255] = i
        out = (len(d), d[n - 1 & 255])
    elif case == "str":
        acc = []
        for i in range(n):
            s = "item" + str(i)
            if s.endswith("77"):
                acc.append(s)
        out = len(acc)
    elif case == "while":
        i = 0
        total = 0
        while i < n:
            total += i
            i += 1
        out = total
    elif case == "attr":
        class P:
            def __init__(self):
                self.x = 1
        p = P()
        total = 0
        for i in range(n):
            total += p.x
            p.x = i & 3
        out = total
    elif case == "comp":
        acc = 0
        for i in range(n // 5):
            ys = [j * 2 for j in range(5)]
            acc += ys[-1] + len(ys)
        out = acc
    elif case == "unpack":
        pairs = [(1, 2), (3, 4), (5, 6)]
        total = 0
        for i in range(n // 3):
            for a, b in pairs:
                total += a * b
        out = total
    elif case == "try":
        d = {1: 2}
        miss = 0
        for i in range(n):
            try:
                d[i & 1]
            except KeyError:
                miss += 1
        out = miss
    elif case == "fstring":
        last = ""
        for i in range(n):
            last = f"{i}:{i + 1}"
        out = last
    elif case == "isinstance":
        vals = [1, "a", 2.5]
        c = 0
        for i in range(n // 3):
            for v in vals:
                if isinstance(v, int):
                    c += 1
        out = c
    elif case == "with":
        import threading
        lock = threading.Lock()
        c = 0
        for i in range(n):
            with lock:
                c += 1
        out = c
    return out


class LongFunctionTests(unittest.TestCase):
    def test_each_loop_of_a_long_function(self):
        n = 150000
        want = {
            "sum": n * (n - 1),
            "append": (n, n - 1),
            "dict": (256, n - 1),
            "str": sum(1 for i in range(n) if i % 100 == 77),
            "while": n * (n - 1) // 2,
            "attr": 1 + sum(i & 3 for i in range(n - 1)),
            "comp": (n // 5) * 13,
            "unpack": (n // 3) * 44,
            "try": n // 2,
            "fstring": f"{n - 1}:{n}",
            "isinstance": n // 3,
            "with": n,
        }
        for case, expect in want.items():
            with self.subTest(case=case):
                self.assertEqual(long_main(case, n), expect)
                self.assertEqual(long_main(case, 30), {
                    "sum": 870, "append": (30, 29), "dict": (30, 29), "str": 0,
                    "while": 435, "attr": 1 + sum(i & 3 for i in range(29)),
                    "comp": 78, "unpack": 440, "try": 15, "fstring": "29:30",
                    "isinstance": 10, "with": 30}[case])


if __name__ == "__main__":
    unittest.main()
