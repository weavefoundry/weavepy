"""Lanes found by the i96 sweep: recursive object-tree helpers and class
name reads over several classes."""

import sys
import unittest

N = 400


class Node:
    __slots__ = ("k", "l", "r")

    def __init__(self, k):
        self.k = k
        self.l = None
        self.r = None


def insert(root, k):
    if root is None:
        return Node(k)
    if k < root.k:
        root.l = insert(root.l, k)
    else:
        root.r = insert(root.r, k)
    return root


def inorder(root, out):
    if root:
        inorder(root.l, out)
        out.append(root.k)
        inorder(root.r, out)


def depth(root):
    if root is None:
        return 0
    return 1 + max(depth(root.l), depth(root.r))


KEYS = [50, 30, 70, 20, 40, 60, 80, 35, 45, 65]


class TreeRecursionTests(unittest.TestCase):
    def test_insert_and_walk(self):
        out = None
        for i in range(N):
            r = None
            for k in KEYS:
                r = insert(r, k)
            out = []
            inorder(r, out)
        self.assertEqual(out, sorted(KEYS))
        self.assertEqual(depth(r), 4)

    def test_mixed_keys_and_raises(self):
        for i in range(N):
            r = None
            for k in (3, 1.5, 2, True, 7):
                r = insert(r, k)
            out = []
            inorder(r, out)
        self.assertEqual(out, [True, 1.5, 2, 3, 7])
        with self.assertRaises(TypeError):
            insert(r, "x")
        with self.assertRaises(AttributeError):
            insert(object(), 1)

    def test_deep_recursion_limit(self):
        r = None
        for k in range(200):
            r = insert(r, k)
        self.assertEqual(depth(r), 200)
        old = sys.getrecursionlimit()
        sys.setrecursionlimit(150)
        try:
            with self.assertRaises(RecursionError):
                insert(r, 1000)
        finally:
            sys.setrecursionlimit(old)

    def test_loop_calls_recursion(self):
        def count(root):
            if root is None:
                return 0
            return 1 + count(root.l) + count(root.r)

        r = None
        for k in range(60):
            r = insert(r, (k * 37) % 61)

        def run(m):
            t = 0
            for j in range(m):
                t += count(r) + j % 3
            return t

        self.assertEqual(run(3000), 3000 * 60 + 3000)
        bad = Node(1)
        bad.l = "leaf"

        def run_bad(m):
            t = 0
            for j in range(m):
                t += count(bad if j == m - 1 else r)
            return t

        with self.assertRaises(AttributeError):
            run_bad(3000)

    def test_rebound_global_callee(self):
        global Node
        saved = Node
        made = []

        class Other(saved):
            __slots__ = ()

            def __init__(self, k):
                super().__init__(k)
                made.append(k)

        r = None
        for k in KEYS:
            r = insert(r, k)
        Node = Other
        try:
            r = insert(r, 99)
        finally:
            Node = saved
        self.assertEqual(made, [99])
        out = []
        inorder(r, out)
        self.assertEqual(out, sorted(KEYS + [99]))


class Num:
    __slots__ = ("v",)

    def __init__(self, v):
        self.v = v


class Add:
    __slots__ = ("l", "r")

    def __init__(self, l, r):
        self.l = l
        self.r = r


class Mul(Add):
    __slots__ = ()


class Visitor:
    def visit(self, node):
        return getattr(self, "visit_" + type(node).__name__)(node)

    def visit_Num(self, n):
        return n.v

    def visit_Add(self, n):
        return self.visit(n.l) + self.visit(n.r)

    def visit_Mul(self, n):
        return self.visit(n.l) * self.visit(n.r)


class Meta(type):
    pass


class TypeNameReadTests(unittest.TestCase):
    def test_visitor(self):
        tree = Add(Mul(Num(2), Num(3)), Add(Num(4), Mul(Num(5), Num(6))))
        v = Visitor()
        out = None
        for i in range(N):
            out = v.visit(tree)
        self.assertEqual(out, 40)

    def test_names_over_many_classes(self):
        class A:
            pass

        class B(A):
            __qualname__ = "Outer.B"

        class C(metaclass=Meta):
            pass

        classes = [A, B, int, dict, C, Visitor, type(None)]

        def run():
            out = None
            for i in range(N):
                out = [(type(x).__name__, type(x).__qualname__) for x in
                       (A(), B(), 1, {}, C(), Visitor(), None)]
            return out

        self.assertEqual(run(), [
            ("A", A.__qualname__),
            ("B", "Outer.B"),
            ("int", "int"),
            ("dict", "dict"),
            ("C", C.__qualname__),
            ("Visitor", "Visitor"),
            ("NoneType", "NoneType"),
        ])
        for c in classes:
            self.assertEqual(c.__name__, type.__dict__["__name__"].__get__(c))

    def test_renamed_class(self):
        class R:
            pass

        def run():
            out = []
            for i in range(N):
                if i == N // 2:
                    R.__name__ = "Renamed"
                    R.__qualname__ = "Q.Renamed"
                out.append((type(R()).__name__, type(R()).__qualname__))
            return out

        out = run()
        self.assertEqual(out[0][0], "R")
        self.assertEqual(out[-1], ("Renamed", "Q.Renamed"))
        self.assertEqual(out.count(("Renamed", "Q.Renamed")), N // 2)

    def test_non_class_receivers(self):
        import types

        ns = types.SimpleNamespace(__name__="ns")

        def f():
            pass

        def run():
            out = None
            for i in range(N):
                out = [x.__name__ for x in (int, f, ns, unittest, Visitor)]
            return out

        self.assertEqual(run(), ["int", "f", "ns", "unittest", "Visitor"])


if __name__ == "__main__":
    unittest.main()
