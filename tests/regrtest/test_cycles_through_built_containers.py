"""Cycles through the lists, dicts, and sets that built-ins return."""

import ast
import collections
import copy
import csv
import gc
import io
import marshal
import os
import re
import select
import sys
import types
import unittest
import weakref

TEXT = "a b,c"
TREE = "def f(a, *b, c=1):\n    return [a.x, {b: c}]\n"


class Kept:
    pass


def tie(box, kept):
    """Make a cycle through box that holds kept."""
    if type(box) is list:
        box += [kept, box]
    elif type(box) is dict:
        box["kept"] = kept
        box["self"] = box
    else:
        kept.box = box
        box.add(kept)


def outlives(make):
    """Whether a cycle through what make() returns is never collected."""
    kept = Kept()
    ref = weakref.ref(kept)
    tie(make(), kept)
    del kept
    gc.collect()
    return ref() is not None


class CyclesThroughBuiltContainers(unittest.TestCase):
    def check(self, makers):
        for make in makers:
            for _ in range(3):
                self.assertFalse(outlives(make), make.__code__.co_names)
            for _ in range(200):
                make()
            self.assertFalse(outlives(make), make.__code__.co_names)

    def test_text(self):
        self.check([
            lambda: TEXT.split(),
            lambda: TEXT.rsplit(","),
            lambda: TEXT.splitlines(),
            lambda: b"a b".split(),
            lambda: str.maketrans("ab", "cd"),
            lambda: re.split("[ ,]", TEXT),
            lambda: re.findall("[a-z]", TEXT),
            lambda: re.match("(?P<x>a)", TEXT).groupdict(),
            lambda: re.compile(",").split(TEXT),
        ])

    def test_files(self):
        self.check([
            lambda: io.StringIO("a\nb\n").readlines(),
            lambda: io.BytesIO(b"a\nb\n").readlines(),
            lambda: io.TextIOWrapper(io.BytesIO(b"a\n")).readlines(),
            lambda: list(csv.reader(["a,b"]))[0],
            lambda: next(csv.DictReader(["a,b", "1,2"])),
            lambda: os.listdir(os.curdir),
        ])

    def test_copies(self):
        self.check([
            lambda: copy.copy({1}),
            lambda: copy.copy([1]),
            lambda: copy.copy({1: 2}),
            lambda: copy.deepcopy([[1]])[0],
            lambda: marshal.loads(marshal.dumps([1, {2: 3}])),
            lambda: marshal.loads(marshal.dumps([1, {2: 3}]))[1],
            lambda: types.MappingProxyType({1: 2}).copy(),
            lambda: {1, 2} | {3},
            lambda: {1: 2} | {3: 4},
            lambda: [1, 2][:1],
            lambda: [1] * 3,
            lambda: [1] + [2],
            lambda: sorted((2, 1)),
            lambda: vars(types.SimpleNamespace(a=1)),
        ])

    def test_select(self):
        self.check([
            lambda: select.select([], [], [], 0)[0]
            if os.name != "nt"
            else [],
        ])

    def test_syntax_trees(self):
        self.check([
            lambda: ast.parse(TREE).body,
            lambda: ast.parse(TREE).body[0].args.args,
            lambda: ast.parse(TREE).body[0].args.kw_defaults,
            lambda: ast.parse(TREE).body[0].body[0].value.elts,
            lambda: ast.Module().body,
        ])

    def test_parents_in_syntax_trees(self):
        def visit():
            tree = ast.parse(TREE)
            for node in ast.walk(tree):
                for child in ast.iter_child_nodes(node):
                    child.parent = node

        def nodes():
            gc.collect()
            return sum(isinstance(x, ast.AST) for x in gc.get_objects())

        visit()
        before = nodes()
        for _ in range(50):
            visit()
        self.assertLessEqual(nodes(), before + 5)

    def test_holders(self):
        class Base:
            pass

        class Sub(Base):
            pass

        def through(hold):
            box = []
            kept = Kept()
            ref = weakref.ref(kept)
            box.append(hold(box))
            box.append(kept)
            del box, kept
            gc.collect()
            return ref() is not None

        def proxy(box):
            one = Sub()
            one.box = box
            return super(Sub, one)

        for _ in range(3):
            self.assertFalse(through(proxy))
            self.assertFalse(
                through(lambda box: types.GenericAlias(list, (box,)))
            )
            for hold in (
                lambda b: types.SimpleNamespace(b=b),
                lambda b: collections.OrderedDict(b=b),
                lambda b: collections.defaultdict(None, b=b),
                lambda b: iter(collections.OrderedDict(b=b).values()),
                lambda b: Dicts(b=b),
                lambda b: Lists([b]),
                lambda b: collections.deque([b]),
            ):
                self.assertFalse(through(hold), hold.__code__.co_names)


class Dicts(dict):
    pass


class Lists(list):
    pass


class Failing:
    """Keeps what it catches, whose frames hold it in turn."""

    def fail(self, n=0):
        if n:
            return self.fail(n - 1)
        raise ValueError

    def closure(self):
        def inner():
            return self

        raise ValueError(inner.__name__)

    def steps(self):
        yield self
        self.fail()

    def keep(self):
        try:
            self.fail(3)
        except ValueError as e:
            self.kept = e

    def keep_closure(self):
        try:
            self.closure()
        except ValueError as e:
            self.kept = e

    def keep_generator(self):
        try:
            list(self.steps())
        except ValueError as e:
            self.kept = e

    def keep_read(self):
        self.keep()
        link = self.kept.__traceback__
        while link:
            self.seen = dict(link.tb_frame.f_locals)
            link = link.tb_next

    def keep_info(self):
        try:
            self.fail(2)
        except ValueError:
            self.kept = sys.exc_info()

    def frame(self):
        self.kept = sys._getframe()

    def keep_frame(self):
        self.frame()

    def keep_running(self):
        def steps():
            yield self

        self.kept = steps()
        next(self.kept)
        self.seen = self.kept.gi_frame


class CyclesThroughFrames(unittest.TestCase):
    def test_kept_exceptions_and_frames(self):
        for name in dir(Failing):
            if not name.startswith("keep"):
                continue
            for _ in range(3):
                one = Failing()
                getattr(one, name)()
                ref = weakref.ref(one)
                del one
                gc.collect()
                self.assertIsNone(ref(), name)

    def test_what_is_held_elsewhere_stays(self):
        def steps(x):
            yield 1
            yield x

        def through(x):
            gen = steps(x)
            next(gen)
            box = [gen, gen.gi_frame, gen.gi_frame.f_locals["x"]]
            box.append(box)

        def closed(x):
            def inner():
                return x

            box = [inner, sys._getframe()]
            box.append(box)

        for make in (through, closed):
            for _ in range(20):
                x = Kept()
                x.me = x
                x.items = [1, 2, x]
                make(x)
                gc.collect()
                self.assertIs(x.me, x)
                self.assertEqual(x.items[:2], [1, 2])


if __name__ == "__main__":
    unittest.main()
