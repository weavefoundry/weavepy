"""A call site whose builtin callee varies call to call.

`ops[name](a, b)` over `operator` functions, sites mixing leaf builtins
with ones that run code or raise, and `isinstance` among them, checked
against the same calls made one way each.
"""

import operator
import unittest


class Key:
    def __init__(self, v):
        self.v = v

    def __index__(self):
        return self.v

    def __lt__(self, other):
        return self.v < other.v


class VaryingCallees(unittest.TestCase):
    def test_operator_table(self):
        ops = {"add": operator.add, "sub": operator.sub, "mul": operator.mul,
               "floordiv": operator.floordiv, "mod": operator.mod}
        names = ("add", "sub", "mul", "add", "floordiv", "mod") * 40
        acc = 7
        want = 7
        for i, name in enumerate(names):
            acc = ops[name](acc, i + 1)
            want = {"add": want + i + 1, "sub": want - (i + 1),
                    "mul": want * (i + 1), "floordiv": want // (i + 1),
                    "mod": want % (i + 1)}[name]
        self.assertEqual(acc, want)

    def test_raising_callee(self):
        fns = [operator.add, operator.truediv, operator.sub]
        out = []
        for k in range(300):
            f = fns[k % 3]
            try:
                out.append(f(k, k % 2))
            except ZeroDivisionError as e:
                out.append(type(e).__name__)
        self.assertEqual(out[:6], [0, 1.0, 2, 4, "ZeroDivisionError", 4])
        self.assertEqual(out.count("ZeroDivisionError"), 50)
        self.assertEqual(len(out), 300)

    def test_mixed_with_code_running_callees(self):
        fns = [len, sorted, abs, max, min, isinstance]
        argsets = {
            len: ([3, 1, 2],),
            sorted: ([Key(3), Key(1), Key(2)],),
            abs: (-4,),
            max: ([Key(1), Key(5)],),
            min: (3, 2),
            isinstance: (3, int),
        }
        for k in range(600):
            f = fns[k % len(fns)]
            r = f(*argsets[f])
            if f is sorted:
                self.assertEqual([x.v for x in r], [1, 2, 3])
            elif f is max:
                self.assertEqual(r.v, 5)
            else:
                self.assertEqual(r, {len: 3, abs: 4, min: 2, isinstance: True}[f])

    def test_isinstance_and_leaf_alternate(self):
        fns = [isinstance, operator.contains, isinstance, operator.eq]
        args = [(1, int), ([1, 2], 2), ("s", (int, str)), (3, 3)]
        for _ in range(200):
            self.assertEqual([f(*a) for f, a in zip(fns, args)],
                             [True, True, True, True])

    def test_bad_arguments_raise(self):
        fns = [operator.add, operator.neg]
        for k in range(200):
            with self.assertRaises(TypeError):
                fns[k % 2](*((1, "a") if k % 2 == 0 else ("a",)))

    def test_index_through_varying_callees(self):
        fns = [operator.getitem, operator.add]
        xs = list(range(10))
        for k in range(200):
            f = fns[k % 2]
            if f is operator.getitem:
                self.assertEqual(f(xs, Key(3)), 3)
            else:
                self.assertEqual(f(k, 1), k + 1)


if __name__ == "__main__":
    unittest.main()
