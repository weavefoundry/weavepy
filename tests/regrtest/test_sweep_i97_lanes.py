"""Lanes found by the i97 sweep: calls that alternate among several
builtins at one site."""

import gc
import operator
import unittest

N = 400


class BuiltinDispatchTests(unittest.TestCase):
    def test_dispatch_table(self):
        handlers = {"add": operator.add, "sub": operator.sub,
                    "mul": operator.mul, "max": max, "min": min,
                    "pow": pow}
        ops = [("add", 1, 2), ("mul", 3, 4), ("sub", 9, 1), ("max", 2, 8),
               ("min", 2, 8), ("pow", 2, 5), ("add", "a", "b")]

        def run():
            out = None
            for i in range(N):
                out = [handlers[op](a, b) for op, a, b in ops]
            return out

        self.assertEqual(run(), [3, 12, 8, 8, 2, 32, "ab"])

    def test_errors_and_rebinding(self):
        fs = [abs, len, operator.neg, str.upper]
        args = [-3, "abc", 4, "x"]

        def run():
            out = None
            for i in range(N):
                out = [f(a) for f, a in zip(fs, args)]
            return out

        self.assertEqual(run(), [3, 3, -4, "X"])
        fs[1] = abs
        with self.assertRaises(TypeError):
            run()
        args[1] = -7
        self.assertEqual(run(), [3, 7, -4, "X"])

    def test_dropped_builtins(self):
        def run(fs):
            out = None
            for i in range(N):
                out = [f(i) for f in fs]
            return out

        for j in range(20):
            fs = [operator.pos, operator.index, abs, hex, oct][j % 3:]
            self.assertEqual(run(fs), [N - 1, N - 1, N - 1, hex(N - 1),
                                       oct(N - 1)][j % 3:])
            del fs
            gc.collect()


class ClassCounterTests(unittest.TestCase):
    def test_counter_in_init(self):
        class K:
            count = 0

            def __init__(self):
                K.count += 1

        for i in range(N):
            K()
        self.assertEqual(K.count, N)

    def test_value_changes_kind(self):
        class Desc:
            def __get__(self, obj, cls):
                return "desc"

        class K:
            v = 0

        def run():
            out = []
            for i in range(N):
                if i == N // 4:
                    K.v = "s"
                elif i == N // 2:
                    K.v = Desc()
                elif i == 3 * N // 4:
                    K.v = staticmethod(len)
                elif i < N // 4:
                    K.v = i
                out.append(K.v)
            return out

        out = run()
        self.assertEqual(out[N // 4 - 1], N // 4 - 1)
        self.assertEqual(out[N // 4], "s")
        self.assertEqual(out[N // 2], "desc")
        self.assertIs(out[-1], len)
        del K.v
        with self.assertRaises(AttributeError):
            K.v


if __name__ == "__main__":
    unittest.main()
