"""ast.walk(), compile() of a tree, and marshal's round trips of code."""

import ast
import marshal
import types
import unittest

SOURCE = '''
import a.b as c
from . import d
class C(B, metaclass=M):
    x: int = 1
    def f(self, a, /, b=2, *c, d=4, **e) -> int:
        global g
        with p as q, r:
            yield [i for i in j] if k else {l: m, **n}
        try:
            return lambda: (o := 1)
        except* E as s:
            raise t from u
        finally:
            del v[1:2, ...]
async def h():
    await w
    [i async for i in j]
    match x:
        case [1, *y] | {'k': 2, **y}:
            pass
        case P(1, q=-2.5 + 3j) if t:
            pass
        case None | 'a' | _:
            pass
type T[U: int, *V, **W] = list[U]
print(f'{a!r:>{b}}', *c, d=1, **e)
assert not a, b
for i in range(3):
    if i: break
    else: continue
while 1 < 2 <= 3 and a or b: pass
'''


def by_fields(node):
    """ast.walk() from iter_fields()."""
    todo = [node]
    while todo:
        node = todo.pop(0)
        for _, value in ast.iter_fields(node):
            if isinstance(value, ast.AST):
                todo.append(value)
            elif isinstance(value, list):
                todo.extend(v for v in value if isinstance(v, ast.AST))
        yield node


class Walk(unittest.TestCase):
    def test_same_nodes(self):
        tree = ast.parse(SOURCE)
        got = list(ast.walk(tree))
        self.assertEqual(list(map(id, got)), list(map(id, by_fields(tree))))
        self.assertGreater(len(got), 150)

    def test_changed_while_walking(self):
        # (A node's children are queued before it's yielded.)
        tree = ast.parse('f(a, b)')
        names = []
        for node in ast.walk(tree):
            if isinstance(node, ast.Call):
                node.args.append(ast.Name('added', ast.Load()))
            elif isinstance(node, ast.Name):
                names.append(node.id)
        self.assertEqual(names, ['f', 'a', 'b'])

    def test_odd_nodes(self):
        class Mine(ast.AST):
            _fields = ('a', 'b', 'gone')

        node = Mine()
        node.a = [ast.Name('x'), 1, None, (ast.Name('no'),)]
        node.b = ast.Name('y')
        self.assertEqual([type(n) for n in ast.walk(node)],
                         [Mine, ast.Name, ast.Name, ast.Load, ast.Load])
        self.assertRaises(AttributeError, list, ast.walk(1))

    def test_a_patched_module(self):
        seen = []
        original = ast.iter_child_nodes

        def watched(node):
            seen.append(type(node))
            return original(node)

        ast.iter_child_nodes = watched
        try:
            list(ast.walk(ast.parse('a')))
        finally:
            ast.iter_child_nodes = original
        self.assertEqual(seen, [ast.Module, ast.Expr, ast.Name, ast.Load])


class Compile(unittest.TestCase):
    def test_a_tree(self):
        tree = ast.parse(SOURCE)
        a = compile(tree, 'f', 'exec')
        b = compile(SOURCE, 'f', 'exec')
        self.assertEqual(a.co_code, b.co_code)
        self.assertEqual(a.co_names, b.co_names)

    def test_faults(self):
        def expr(node):
            return ast.fix_missing_locations(ast.Expression(node))

        name = ast.Name('x', ast.Load())
        for node, error, text in (
                (ast.Name('x', ast.Store()), ValueError, 'must have Load'),
                (ast.Name('None', ast.Load()), ValueError, "'None'"),
                (ast.BoolOp(ast.And(), [name]), ValueError, 'less than 2'),
                (ast.Compare(name, [], []), ValueError, 'no comparators'),
                (ast.Dict([name], []), ValueError, 'same number'),
                (ast.Constant([1]), TypeError, 'invalid type'),
                (ast.ListComp(name, []), ValueError, 'no generators'),
                (ast.Call(name, [None], []), ValueError, 'None')):
            with self.subTest(text=text):
                with self.assertRaisesRegex(error, text):
                    compile(expr(node), 'f', 'eval')
        for body, text in (
                ([ast.Delete([])], 'empty targets'),
                ([ast.If(name, [], [])], 'empty body'),
                ([ast.Try([ast.Pass()], [], [], [])], 'neither except'),
                ([ast.Assign([name], name)], 'must have Store')):
            with self.subTest(text=text):
                tree = ast.fix_missing_locations(ast.Module(body, []))
                with self.assertRaisesRegex(ValueError, text):
                    compile(tree, 'f', 'exec')

    def test_a_node_without_a_line(self):
        tree = ast.Module([ast.Expr(ast.Name('x', ast.Load()))], [])
        with self.assertRaisesRegex(TypeError, 'lineno'):
            compile(tree, 'f', 'exec')


class Marshal(unittest.TestCase):
    def same_code(self, a, b):
        self.assertEqual(a, b)
        for name in ('co_code', 'co_names', 'co_varnames', 'co_freevars',
                     'co_cellvars', 'co_filename', 'co_name', 'co_qualname',
                     'co_firstlineno', 'co_flags', 'co_linetable',
                     'co_exceptiontable', 'co_argcount'):
            self.assertEqual(getattr(a, name), getattr(b, name))
        self.assertEqual(len(a.co_consts), len(b.co_consts))
        for x, y in zip(a.co_consts, b.co_consts):
            if isinstance(x, types.CodeType):
                self.same_code(x, y)
            else:
                self.assertEqual((type(x), repr(x)), (type(y), repr(y)))

    def test_code(self):
        code = compile(SOURCE, 'f', 'exec')
        data = marshal.dumps(code)
        self.same_code(marshal.loads(data), code)
        self.assertEqual(marshal.dumps(marshal.loads(data)),
                         marshal.dumps(marshal.loads(data)))

    def test_it_still_runs(self):
        source = ('def f(n, k=("a", 1.5, frozenset({2, 3}))):\n'
                  '    def g(): return n, k\n'
                  '    return g()\n'
                  'r = [f(i) for i in range(3)]\n')
        code = marshal.loads(marshal.dumps(compile(source, 'f', 'exec')))
        space = {}
        exec(code, space)
        self.assertEqual(space['r'][2], (2, ('a', 1.5, frozenset({2, 3}))))

    def test_data(self):
        shared = 'a shared string'
        values = [None, True, 0, -5, 1 << 31, 1 << 80, -(1 << 80), 1.5, 2j,
                  '', 'x', shared, shared, '\xe9', '\u20ac' * 300, 'z' * 300,
                  '\ud800', b'', b'ab', (), (1,), tuple(range(300)), [1, [2]],
                  {'k': (1, 2)}, {3, 4}, frozenset('a'), Ellipsis]
        for version in range(5):
            data = marshal.dumps(values, version)
            self.assertEqual(marshal.loads(data), values)
            self.assertEqual(marshal.loads(bytearray(data)), values)

    def test_streams_that_end_early(self):
        data = marshal.dumps([1, 'abc', (b'x', 2.5), {'k': 1}])
        for end in range(len(data)):
            with self.assertRaises((EOFError, ValueError, TypeError)):
                marshal.loads(data[:end])


if __name__ == '__main__':
    unittest.main()
