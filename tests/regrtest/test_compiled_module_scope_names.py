"""Module-scope loops in compiled code: `LOAD_NAME` and `STORE_NAME`.

A module's body (or `exec(code, g)`) reads names from its globals, then
the builtins, and binds them in its globals. Compiled loops cache those
reads; rebinding, shadowing a builtin, deleting a name, a separate
namespace (`exec(code, g, l)`, a class body) and finalizers of displaced
values must all behave as CPython's interpreter does.
"""

import unittest

N = 20000
H = N // 2


def run(src, g=None, l=None):
    g = {} if g is None else g
    src = src.replace("NN", str(N)).replace("HH", str(H))
    code = compile(src, "<module-scope>", "exec")
    if l is None:
        exec(code, g)
    else:
        exec(code, g, l)
    return g


class ModuleScopeNameTests(unittest.TestCase):
    def test_reads_and_stores(self):
        g = run(
            "total = 0\n"
            "items = [1, 2, 3]\n"
            "for i in range(NN):\n"
            "    total += len(items) + i\n"
            "    last = i\n"
        )
        self.assertEqual(g["total"], 3 * N + sum(range(N)))
        self.assertEqual(g["last"], N - 1)

    def test_shadow_builtin_mid_loop(self):
        g = run(
            "out = []\n"
            "for i in range(NN):\n"
            "    if i == HH:\n"
            "        len = lambda x: -1\n"
            "    out.append(len('ab'))\n"
            "del len\n"
            "after = len('abc')\n"
        )
        self.assertEqual(g["out"][:H], [2] * H)
        self.assertEqual(g["out"][H:], [-1] * (N - H))
        self.assertEqual(g["after"], 3)

    def test_rebinding_global_read(self):
        g = run(
            "k = 1\n"
            "acc = 0\n"
            "for i in range(NN):\n"
            "    acc += k\n"
            "    k = i % 3\n"
        )
        expect = 1 + sum(i % 3 for i in range(N - 1))
        self.assertEqual(g["acc"], expect)

    def test_deleted_name_raises(self):
        g = run(
            "x = 5\n"
            "seen = 0\n"
            "for i in range(NN):\n"
            "    if i == HH:\n"
            "        del x\n"
            "    try:\n"
            "        seen += x\n"
            "    except NameError as e:\n"
            "        msg = str(e)\n"
            "        break\n"
        )
        self.assertEqual(g["seen"], 5 * H)
        self.assertEqual(g["msg"], "name 'x' is not defined")

    def test_custom_builtins(self):
        g = {"__builtins__": {"len": lambda x: 7, "range": range}}
        run(
            "s = 0\n"
            "for i in range(NN):\n"
            "    s += len(i)\n",
            g,
        )
        self.assertEqual(g["s"], 7 * N)

    def test_separate_locals(self):
        g = {"base": 10}
        l = {}
        run(
            "acc = 0\n"
            "for i in range(NN):\n"
            "    acc += base\n"
            "base = -1\n",
            g,
            l,
        )
        self.assertEqual(l["acc"], 10 * N)
        self.assertEqual(l["base"], -1)
        self.assertEqual(g["base"], 10)
        self.assertNotIn("acc", g)

    def test_class_body_loop(self):
        g = run(
            "class C:\n"
            "    total = 0\n"
            "    for i in range(NN):\n"
            "        total += i\n"
            "    names = [n for n in ('a', 'b')]\n"
        )
        C = g["C"]
        self.assertEqual(C.total, sum(range(N)))
        self.assertEqual(C.i, N - 1)
        self.assertEqual(C.names, ["a", "b"])
        self.assertNotIn("total", g)

    def test_finalizers_of_displaced_values(self):
        log = []

        class Noisy:
            def __init__(self, n):
                self.n = n

            def __del__(self):
                log.append(self.n)

        run(
            "for i in range(NN):\n"
            "    obj = Noisy(i)\n"
            "del obj\n",
            {"Noisy": Noisy},
        )
        self.assertEqual(log, list(range(N)))

    def test_functions_and_classes_in_loop(self):
        g = run(
            "made = []\n"
            "for i in range(NN):\n"
            "    def f(x, i=i):\n"
            "        return x + i\n"
            "    made.append(f(1))\n"
            "class K:\n"
            "    pass\n"
            "objs = [K() for _ in range(10)]\n"
        )
        self.assertEqual(g["made"], [1 + i for i in range(N)])
        self.assertEqual(len(g["objs"]), 10)

    def test_globals_and_vars_agree(self):
        g = run(
            "for i in range(NN):\n"
            "    globals()['mirror'] = i\n"
            "    seen = mirror\n"
        )
        self.assertEqual((g["mirror"], g["seen"]), (N - 1, N - 1))


if __name__ == "__main__":
    unittest.main()
