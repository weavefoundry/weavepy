"""Calls of callables an instance holds, and of methods over many classes.

`self.fn(x)` where `fn` is the instance's own attribute calls that value,
with no receiver, wherever the instance keeps it (its class's shared
layout, a real dictionary, a `__slots__` member); a site that calls one
method name over many classes binds each class's function unless the
instance holds the name itself. Each case runs hot and must agree with
CPython, across changes to the instance and to the class while the site
is warm.
"""

import unittest

N = 400


class Holder:
    def __init__(self, fn):
        self.fn = fn

    def call(self, x):
        return self.fn(x, 1)


class Slotted:
    __slots__ = ("fn",)

    def __init__(self, fn):
        self.fn = fn


def add(a, b):
    return a + b


def sub(a, b):
    return a - b


def make_classes(n):
    out = []
    for k in range(n):
        class Node:
            tag = k

            def eval(self):
                return self.tag * 2

        out.append(Node)
    return out


class InstanceHeldCallableTests(unittest.TestCase):
    def test_lambda_def_and_builtin(self):
        def run():
            hs = [Holder(lambda a, b: a * b), Holder(add), Holder(max)]
            out = set()
            for i in range(N):
                out.add(tuple(h.fn(i % 3, 1) for h in hs))
                out.add(tuple(h.call(i % 3) for h in hs))
            return sorted(out)

        self.assertEqual(run(), [(0, 1, 1), (1, 2, 1), (2, 3, 2)])

    def test_replaced_while_warm(self):
        def run():
            h = Holder(add)
            out = []
            for i in range(N):
                if i == N // 2:
                    h.fn = sub
                if i == N - 10:
                    del h.fn
                    Holder.fn = lambda self, a, b: ("class", a, b)
                out.append(h.fn(5, 2))
            del Holder.fn
            return out[0], out[N // 2], out[-1], len(set(out))

        self.assertEqual(run(), (7, 3, ("class", 5, 2), 3))

    def test_real_dictionary_and_slots(self):
        def run():
            odd = Holder(add)
            odd.__dict__["later"] = 1
            vars(odd)["fn"] = sub
            sl = Slotted(add)
            out = set()
            for i in range(N):
                out.add((odd.fn(i % 2, 1), sl.fn(i % 2, 1)))
                if i == N // 2:
                    sl.fn = sub
            return sorted(out)

        self.assertEqual(run(), [(-1, -1), (-1, 1), (0, 0), (0, 2)])

    def test_other_layouts_at_one_site(self):
        def run():
            a = Holder(add)
            b = Holder(sub)
            b.extra = 1
            c = Holder(add)
            del c.fn
            c.first = 0
            c.fn = sub
            objs = [a, b, c]
            out = set()
            for i in range(N):
                o = objs[i % 3]
                out.add((i % 3, o.fn(4, 1)))
            return sorted(out)

        self.assertEqual(run(), [(0, 5), (1, 3), (2, 3)])

    def test_raising_callable(self):
        def boom(a, b):
            raise KeyError(a)

        def run():
            h = Holder(boom)
            seen = set()
            for i in range(N):
                try:
                    h.fn(i % 2, 0)
                except KeyError as e:
                    seen.add(e.args[0])
            return seen

        self.assertEqual(run(), {0, 1})


class ManyClassMethodTests(unittest.TestCase):
    def test_eight_classes(self):
        def run():
            objs = [cls() for cls in make_classes(8)]
            total = 0
            for i in range(N):
                for o in objs:
                    total += o.eval()
            return total

        self.assertEqual(run(), N * 2 * sum(range(8)))

    def test_instance_takes_the_name(self):
        def run():
            objs = [cls() for cls in make_classes(8)]
            for o in objs:
                o.a = 1
            out = set()
            for i in range(N):
                if i == N // 2:
                    objs[3].eval = lambda: "own"
                    objs[5].b = 2
                for o in objs:
                    out.add(o.eval())
            return sorted(out, key=str)

        self.assertEqual(run(), [0, 10, 12, 14, 2, 4, 6, 8, "own"])

    def test_name_first_then_others(self):
        def run():
            classes = make_classes(8)
            out = set()
            for i in range(N):
                for k, cls in enumerate(classes):
                    o = cls()
                    if (i + k) % 3 == 0:
                        o.eval = lambda k=k: -k
                    o.x = 1
                    o.y = 2
                    out.add(o.eval())
            return sorted(out)

        self.assertEqual(
            run(), [-7, -6, -5, -4, -3, -2, -1, 0, 2, 4, 6, 8, 10, 12, 14]
        )

    def test_method_replaced_on_one_class(self):
        def run():
            classes = make_classes(8)
            objs = [cls() for cls in classes]
            out = set()
            for i in range(N):
                if i == N // 2:
                    classes[2].eval = lambda self: "new"
                for o in objs:
                    out.add(o.eval())
            return sorted(out, key=str)

        self.assertEqual(run(), [0, 10, 12, 14, 2, 4, 6, 8, "new"])

    def test_after_deletions(self):
        def run():
            classes = make_classes(8)
            out = set()
            for i in range(N // 4):
                for k, cls in enumerate(classes):
                    o = cls()
                    o.a = 1
                    o.eval = lambda: "own"
                    o.b = 2
                    out.add(o.eval())
                    del o.a
                    out.add(o.eval())
                    del o.eval
                    out.add(o.eval())
            return sorted(out, key=str)

        self.assertEqual(run(), [0, 10, 12, 14, 2, 4, 6, 8, "own"])

    def test_recursive_walk(self):
        class Leaf:
            def __init__(self, v):
                self.v = v

            def total(self):
                return self.v

        class Pair:
            def __init__(self, left, right):
                self.left = left
                self.right = right

            def total(self):
                return self.left.total() + self.right.total()

        class Neg:
            def __init__(self, inner):
                self.inner = inner

            def total(self):
                return -self.inner.total()

        def build(d):
            if d == 0:
                return Leaf(1)
            if d % 3 == 0:
                return Neg(build(d - 1))
            return Pair(build(d - 1), build(d - 1))

        def run():
            tree = build(7)
            return {tree.total() for i in range(40)}

        self.assertEqual(run(), {32})


if __name__ == "__main__":
    unittest.main()
