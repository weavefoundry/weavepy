"""Calls of `ast`'s node classes, from hot code.

A node class makes its nodes without its Python `__init__` while it stays as
it is; these check what the calls make, warn of, and raise, before and after
a class changes.
"""

import ast
import copy
import unittest
import warnings

N = 1200


def shape(node):
    return type(node).__name__, sorted(vars(node))


class NodeTests(unittest.TestCase):
    def test_positions_and_keywords(self):
        load = ast.Load()

        def hot():
            for i in range(N):
                out = (
                    ast.Name("x", load),
                    ast.Name("x"),
                    ast.Name(id="x", ctx=load),
                    ast.Name("x", ctx=load, lineno=i, col_offset=2),
                    ast.Constant(i),
                    ast.Constant(value=i, kind="u"),
                    ast.Call(load, [i], []),
                    ast.Call(func=load),
                    ast.Assign([i], load),
                    ast.Assign(targets=[i], value=load, lineno=i),
                    ast.Load(),
                    ast.arguments(),
                    ast.Return(),
                )
            return out

        out = hot()
        self.assertEqual(
            [shape(n) for n in out],
            [
                ("Name", ["ctx", "id"]),
                ("Name", ["ctx", "id"]),
                ("Name", ["ctx", "id"]),
                ("Name", ["col_offset", "ctx", "id", "lineno"]),
                ("Constant", ["value"]),
                ("Constant", ["kind", "value"]),
                ("Call", ["args", "func", "keywords"]),
                ("Call", ["args", "func", "keywords"]),
                ("Assign", ["targets", "value"]),
                ("Assign", ["lineno", "targets", "value"]),
                ("Load", []),
                (
                    "arguments",
                    ["args", "defaults", "kw_defaults", "kwonlyargs", "posonlyargs"],
                ),
                ("Return", []),
            ],
        )
        self.assertIs(out[0].ctx, load)
        self.assertIsInstance(out[1].ctx, ast.Load)
        self.assertIs(ast.Name("a").ctx, ast.Name("b").ctx)
        self.assertEqual(out[3].lineno, N - 1)
        self.assertEqual(out[5].kind, "u")
        self.assertIsNone(out[4].kind)
        self.assertIsNone(out[-1].value)
        self.assertEqual(out[7].args, [])
        self.assertEqual(vars(out[6]), {"func": load, "args": [N - 1], "keywords": []})

    def test_lists_are_new(self):
        def hot():
            nodes = [ast.Call(func=None) for _ in range(N)]
            nodes[0].args.append(1)
            return nodes

        nodes = hot()
        self.assertEqual(nodes[1].args, [])
        self.assertIsNot(nodes[1].args, nodes[1].keywords)
        self.assertIsNot(nodes[1].args, nodes[2].args)

    def test_warnings(self):
        calls = [
            (
                lambda: ast.Name(),
                "Name.__init__ missing 1 required positional argument: 'id'.",
            ),
            (
                lambda: ast.Name("x", foo=1),
                "Name.__init__ got an unexpected keyword argument 'foo'.",
            ),
        ]
        for call, expected in calls:
            with self.subTest(expected):
                for _ in range(300):
                    with warnings.catch_warnings(record=True) as log:
                        warnings.simplefilter("always")
                        call()
                    self.assertEqual(len(log), 1)
                    self.assertTrue(str(log[0].message).startswith(expected))
                    self.assertIs(log[0].category, DeprecationWarning)
                    self.assertEqual(log[0].filename, __file__)

    def test_errors(self):
        calls = [
            (
                lambda: ast.Name("x", None, 3),
                "Name constructor takes at most 2 positional arguments",
            ),
            (
                lambda: ast.Name("x", id="y"),
                "Name got multiple values for argument 'id'",
            ),
            (
                lambda: ast.Load(1),
                "Load constructor takes at most 0 positional arguments",
            ),
        ]
        for call, expected in calls:
            with self.subTest(expected):
                for _ in range(300):
                    with self.assertRaises(TypeError) as cm:
                        call()
                    self.assertEqual(str(cm.exception), expected)

    def test_subclasses(self):
        class Named(ast.Name):
            pass

        class Counted(ast.Name):
            made = 0

            def __init__(self, *args, **kwargs):
                Counted.made += 1
                super().__init__(*args, **kwargs)

        class Fielded(ast.expr):
            _fields = ("left", "right")

        def hot():
            for i in range(N):
                out = (
                    Named("x", ctx=None),
                    Counted(id=i, ctx=None),
                    Fielded(i, right=2),
                )
            return out

        with warnings.catch_warnings():
            warnings.simplefilter("ignore")
            a, b, c = hot()
        self.assertEqual((type(a), vars(a)), (Named, {"id": "x", "ctx": None}))
        self.assertEqual((type(b), vars(b)), (Counted, {"id": N - 1, "ctx": None}))
        self.assertEqual(Counted.made, N)
        self.assertEqual((type(c), vars(c)), (Fielded, {"left": N - 1, "right": 2}))

    def test_a_class_that_changes(self):
        def hot(n):
            for i in range(n):
                node = ast.Starred(i, ctx=None)
            return node

        hot(N)
        old = ast.Starred.__init__
        seen = []

        def init(self, *args, **kwargs):
            seen.append(args)
            old(self, *args, **kwargs)

        ast.Starred.__init__ = init
        try:
            node = hot(3)
        finally:
            del ast.Starred.__init__
        self.assertEqual(seen, [(0,), (1,), (2,)])
        self.assertEqual(vars(node), {"value": 2, "ctx": None})
        self.assertEqual(vars(hot(N)), {"value": N - 1, "ctx": None})
        self.assertEqual(len(seen), 3)

    def test_a_property_on_a_class(self):
        def hot(n):
            for i in range(n):
                node = ast.Await(value=i)
            return node

        hot(N)
        stored = []
        ast.Await.value = property(lambda self: 7, lambda self, v: stored.append(v))
        try:
            node = hot(2)
            self.assertEqual(node.value, 7)
        finally:
            del ast.Await.value
        self.assertEqual(stored, [0, 1])
        self.assertEqual(hot(5).value, 4)

    def test_nodes_work(self):
        def hot():
            for i in range(200):
                tree = ast.Expression(
                    ast.BinOp(
                        left=ast.Constant(i), op=ast.Add(), right=ast.Constant(2)
                    )
                )
                ast.fix_missing_locations(tree)
                self.assertEqual(eval(compile(tree, "<t>", "eval")), i + 2)
            return tree

        tree = hot()
        self.assertEqual(ast.unparse(tree), "199 + 2")
        again = copy.deepcopy(tree)
        self.assertEqual(ast.dump(again), ast.dump(tree))
        self.assertEqual(
            ast.dump(ast.copy_location(ast.Name("a"), tree.body), include_attributes=True),
            "Name(id='a', ctx=Load(), lineno=1, col_offset=0, end_lineno=1, "
            "end_col_offset=0)",
        )


if __name__ == "__main__":
    unittest.main()
