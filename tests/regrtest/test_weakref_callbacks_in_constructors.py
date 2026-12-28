"""Weak references whose callback is the object being made: each is called
once, when the referent dies, and never on an object that was half made."""

import ast
import gc
import itertools
import unittest
import weakref

counter = itertools.count()


class Finalizer:
    """As `multiprocessing.util.Finalize` works."""

    registry = {}
    seen = []

    def __init__(self, obj, *args):
        self.ref = weakref.ref(obj, self)
        self.args = args
        self.key = next(counter)
        self.registry[self.key] = self

    def __call__(self, ref=None):
        self.seen.append((sorted(vars(self)), ref is self.ref))
        del self.registry[self.key]


class ByMethod:
    """The callback is a bound method of the object."""

    calls = []

    def __init__(self, obj):
        self.ref = weakref.ref(obj, self.gone)
        self.key = next(counter)

    def gone(self, ref):
        self.calls.append(self.key)


class Owner:
    def __init__(self):
        self.finalizer = Finalizer(self, 1, 2)


class Referent:
    pass


class CallbacksInConstructors(unittest.TestCase):
    def setUp(self):
        Finalizer.registry.clear()
        Finalizer.seen.clear()
        ByMethod.calls.clear()

    def test_owner_and_finalizer(self):
        n = 300
        for _ in range(n):
            owner = Owner()
            self.assertIs(owner.finalizer.ref(), owner)
        del owner
        gc.collect()
        self.assertEqual(len(Finalizer.seen), n)
        for names, same in Finalizer.seen:
            self.assertEqual(names, ["args", "key", "ref"])
            self.assertTrue(same)
        self.assertEqual(Finalizer.registry, {})

    def test_separate_referents(self):
        n = 300
        for _ in range(n):
            referent = Referent()
            Finalizer(referent)
            self.assertEqual(weakref.getweakrefcount(referent), 1)
            del referent
        self.assertEqual(len(Finalizer.seen), n)
        self.assertEqual(Finalizer.registry, {})

    def test_bound_method(self):
        keys = []
        for _ in range(300):
            referent = Referent()
            made = ByMethod(referent)
            keys.append(made.key)
            self.assertEqual(weakref.getweakrefcount(referent), 1)
            del referent
        self.assertEqual(ByMethod.calls, keys)

    def test_plain_reference(self):
        class Holder:
            def __init__(self, obj):
                self.ref = weakref.ref(obj, None)
                self.key = next(counter)

        referent = Referent()
        first = weakref.ref(referent)
        for _ in range(100):
            holder = Holder(referent)
            self.assertIs(holder.ref, first)
        self.assertEqual(weakref.getweakrefcount(referent), 1)


class FrozenSets(unittest.TestCase):
    def test_reference(self):
        called = []
        value = frozenset(["a", "b", object()])
        ref = weakref.ref(value, called.append)
        self.assertIs(ref(), value)
        self.assertEqual(weakref.getweakrefs(value), [ref])
        del value
        gc.collect()
        self.assertIsNone(ref())
        self.assertEqual(called, [ref])

    def test_weak_collections(self):
        values = [frozenset([i, i + 1]) for i in range(20)]
        by_key = weakref.WeakValueDictionary(enumerate(values))
        members = weakref.WeakSet(values)
        self.assertEqual(len(by_key), 20)
        self.assertIn(frozenset([3, 4]), members)
        del values[5:]
        gc.collect()
        self.assertEqual(sorted(by_key), [0, 1, 2, 3, 4])
        self.assertEqual(len(members), 5)


class Trees(unittest.TestCase):
    """Walking and compiling a tree leaves its nodes as they were."""

    SOURCE = "def f(a, *b, c=1):\n    x = [a, b[0], *c]\n    return {x: ...}\n"

    def test_nodes_stay(self):
        tree = ast.parse(self.SOURCE)
        before = ast.dump(tree, include_attributes=True)
        kinds = [type(node).__name__ for node in ast.walk(tree)]
        self.assertEqual(kinds.count("Name"), 5)
        compile(tree, "<tree>", "exec")
        self.assertEqual(ast.dump(tree, include_attributes=True), before)
        for node in ast.walk(tree):
            for name in node._fields:
                self.assertIs(getattr(node, name), vars(node)[name])

    def test_changed_nodes(self):
        tree = ast.parse("x = 1 + 2")
        for node in ast.walk(tree):
            node.note = type(node).__name__
            if isinstance(node, ast.Constant):
                node.value *= 10
        space = {}
        exec(compile(tree, "<tree>", "exec"), space)
        self.assertEqual(space["x"], 30)
        del tree.body[0].value
        self.assertEqual(
            [type(node).__name__ for node in ast.iter_child_nodes(tree.body[0])],
            ["Name"],
        )
        with self.assertRaises(TypeError):
            compile(tree, "<tree>", "exec")
        tree.body[0].value = ast.Constant(4)
        with self.assertRaises(TypeError):
            compile(tree, "<tree>", "exec")
        ast.fix_missing_locations(tree)
        exec(compile(tree, "<tree>", "exec"), space)
        self.assertEqual(space["x"], 4)

    def test_dictionary_keys(self):
        class Key(str):
            def __eq__(self, other):
                raise ZeroDivisionError

            __hash__ = str.__hash__

        node = ast.Name("x", ast.Load())
        vars(node)[Key("other")] = 1
        self.assertEqual(len(list(ast.walk(node))), 2)


if __name__ == "__main__":
    unittest.main()
