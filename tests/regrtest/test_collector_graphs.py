"""What a cycle collection frees and what it leaves, over graphs that go
through every kind of container and iterator."""
import collections
import functools
import gc
import itertools
import random
import types
import unittest
import weakref


class Node:
    def __init__(self, key=None):
        self.key = key

    def method(self):
        return self.key


class Slotted:
    __slots__ = 'key', 'link', '__weakref__'

    def __init__(self, key=None):
        self.key = key
        self.link = None


def closure(x):
    def inner():
        return x
    return inner


def generator(x):
    yield 1
    yield x


def started(it):
    next(it)
    return it


# Each makes something that keeps `x` alive.
WRAPS = {
    'list': lambda x: [x],
    'dict value': lambda x: {'a': x},
    'dict in list': lambda x: [1, {'a': [x]}],
    'tuple': lambda x: (x,),
    'nested tuples': lambda x: ((((x,),),),),
    'set': lambda x: {x},
    'frozenset': lambda x: frozenset([x]),
    'closure': closure,
    'generator': lambda x: started(generator(x)),
    'method': lambda x: x.method,
    'list iterator': lambda x: iter([x]),
    'reversed': lambda x: reversed([x]),
    'values view': lambda x: {'a': x}.values(),
    'deque': lambda x: collections.deque([x]),
    'OrderedDict': lambda x: collections.OrderedDict(a=x),
    'defaultdict': lambda x: collections.defaultdict(list, a=[x]),
    'partial': lambda x: functools.partial(len, x),
    'namespace': lambda x: types.SimpleNamespace(a=x),
    'mapping proxy': lambda x: types.MappingProxyType({'a': x}),
    'slice': lambda x: slice(x, None),
    'property': lambda x: property(closure(x)),
    'staticmethod': lambda x: staticmethod(closure(x)),
    'classmethod': lambda x: classmethod(closure(x)),
    'enumerate': lambda x: enumerate([x]),
    'map': lambda x: map(len, [x]),
    'map function': lambda x: map(x.method, [1]),
    'filter': lambda x: filter(None, [x]),
    'zip': lambda x: zip([x], [1]),
    'zip under way': lambda x: started(zip([x, x], [1, 2])),
    'zip result': lambda x: next(zip([x, x], [1, 2])),
    'chain': lambda x: itertools.chain([x]),
    'islice': lambda x: itertools.islice([x], 3),
    'cycle': lambda x: itertools.cycle([x]),
    'repeat': lambda x: itertools.repeat(x),
    'product': lambda x: itertools.product([x], [1]),
    'combinations': lambda x: itertools.combinations((x, 1), 1),
    'permutations': lambda x: itertools.permutations((x,)),
    'groupby': lambda x: itertools.groupby([x]),
}


def count_alive(refs):
    return sum(r() is not None for r in refs)


class CollectorGraphs(unittest.TestCase):
    def setUp(self):
        gc.collect()
        self.enabled = gc.isenabled()
        gc.disable()

    def tearDown(self):
        if self.enabled:
            gc.enable()

    def test_a_cycle_through_each_kind_is_freed(self):
        for name, wrap in WRAPS.items():
            for depth in 1, 2:
                with self.subTest(name=name, depth=depth):
                    refs = []
                    for i in range(5):
                        node = Node(i)
                        link = wrap(node)
                        if depth == 2:
                            link = [link, (link,)]
                        node.link = link
                        refs.append(weakref.ref(node))
                    node = link = None
                    gc.collect()
                    self.assertEqual(count_alive(refs), 0)

    def test_what_is_reached_from_outside_stays(self):
        for name, wrap in WRAPS.items():
            with self.subTest(name=name):
                node = Node(7)
                node.link = wrap(node)
                ref = weakref.ref(node)
                held = [wrap(node)]
                node = None
                gc.collect()
                gc.collect()
                self.assertIsNotNone(ref())
                self.assertEqual(ref().key, 7)
                held.clear()
                gc.collect()
                self.assertIsNone(ref())

    def test_a_tuple_shared_with_an_iterator(self):
        # The pool is the program's own tuple: the iterator holds the tuple,
        # not what is in it.
        for make in (lambda t: itertools.combinations(t, 1),
                     lambda t: itertools.permutations(t),
                     lambda t: itertools.combinations_with_replacement(t, 1),
                     lambda t: itertools.product(t)):
            node = Node()
            pool = (node, [node])
            node.link = make(pool)
            ref = weakref.ref(node)
            node = None
            gc.collect()
            self.assertIs(pool[0], ref())
            self.assertIs(next(ref().link)[0], pool[0])
            pool = None
            gc.collect()
            self.assertIsNone(ref())

    def test_a_long_chain_of_containers(self):
        first = Node()
        ref = weakref.ref(first)
        link = first
        for i in range(3000):
            link = [link] if i % 2 else {'n': link}
        first.link = link
        link = None
        gc.collect()
        self.assertIsNotNone(ref())
        first = None
        gc.collect()
        self.assertIsNone(ref())

    def test_survivors_of_each_generation(self):
        keep = []
        refs = []
        for generation in 0, 1, 2, 0, 1, 2:
            for i in range(50):
                node = Node(i)
                node.link = [node]
                keep.append(node)
                refs.append(weakref.ref(node))
            node = None
            gc.collect(generation)
            self.assertEqual(count_alive(refs), len(refs))
        self.assertEqual([n.link[0] is n for n in keep], [True] * len(keep))
        del keep[::2]
        gc.collect()
        self.assertEqual(count_alive(refs), len(keep))
        keep.clear()
        gc.collect()
        self.assertEqual(count_alive(refs), 0)

    def test_freeze_and_unfreeze(self):
        node = Node()
        node.link = {'a': [node]}
        ref = weakref.ref(node)
        gc.freeze()
        self.assertGreater(gc.get_freeze_count(), 0)
        node = None
        gc.collect()
        self.assertIsNotNone(ref())
        gc.unfreeze()
        self.assertEqual(gc.get_freeze_count(), 0)
        gc.collect()
        self.assertIsNone(ref())

    def test_dead_objects_give_their_places_up(self):
        # Objects die between collections, in every order, and others take
        # their addresses: each collection sees the live ones only.
        rng = random.Random(5)
        live = {}
        for turn in range(30):
            for i in range(200):
                live[turn, i] = rng.choice(
                    [list, dict, set, lambda: [[]], lambda: {'a': []}])()
            for key in rng.sample(sorted(live), 150):
                del live[key]
            gc.collect(turn % 3)
        tracked = {id(o) for o in gc.get_objects()}
        lists = [v for v in live.values() if type(v) is list and v]
        self.assertTrue(lists)
        self.assertTrue(all(id(v) in tracked for v in lists))
        self.assertEqual(sorted({type(v).__name__ for v in live.values()}),
                         ['dict', 'list', 'set'])

    def test_finalizers_and_callbacks_run_once(self):
        ran = []

        class Final(Node):
            def __del__(self):
                ran.append(self.key)

        called = []
        refs = []
        for i in range(20):
            node = Final(i)
            other = Slotted(i)
            node.link = [other]
            other.link = (node, {'n': node})
            refs.append(weakref.ref(other, lambda r, i=i: called.append(i)))
        node = other = None
        gc.collect()
        gc.collect()
        self.assertEqual(sorted(ran), list(range(20)))
        self.assertEqual(count_alive(refs), 0)
        self.assertLessEqual(len(called), 20)

    def test_a_finalizer_that_brings_its_object_back(self):
        back = []

        class Back(Node):
            def __del__(self):
                back.append(self)

        node = Back(3)
        node.link = [{'n': node}]
        ref = weakref.ref(node.link[0]['n'])
        node = None
        gc.collect()
        self.assertEqual(len(back), 1)
        self.assertIs(back[0].link[0]['n'], back[0])
        back.clear()
        gc.collect()
        gc.collect()
        self.assertEqual(back, [])
        self.assertIsNone(ref())

    def test_random_graphs(self):
        # What is alive after a collection is what the roots reach.
        wraps = [wrap for name, wrap in WRAPS.items()
                 if name not in ('method', 'map function', 'set', 'frozenset')]
        for seed in range(6):
            rng = random.Random(seed)
            nodes = {}
            edges = {}
            refs = {}
            for turn in range(12):
                for i in range(30):
                    key = turn * 30 + i
                    node = nodes[key] = Node(key)
                    refs[key] = weakref.ref(node)
                    edges[key] = []
                    if len(nodes) > 1:
                        for j in range(rng.randrange(4)):
                            a = rng.choice(list(nodes))
                            b = rng.choice(list(nodes))
                            link = nodes[b]
                            for _ in range(rng.randrange(3)):
                                link = rng.choice(wraps)(link)
                            setattr(nodes[a], 'to%d_%d' % (key, j), link)
                            edges[a].append(b)
                    node = link = None
                for key in rng.sample(list(nodes), len(nodes) // 2):
                    del nodes[key]
                if turn % 3 == 1:
                    gc.collect(turn % 2)
                gc.collect()
                reached = set()
                grey = list(nodes)
                while grey:
                    key = grey.pop()
                    if key not in reached:
                        reached.add(key)
                        grey.extend(edges[key])
                alive = {k for k, r in refs.items() if r() is not None}
                self.assertEqual(alive, reached)
                refs = {k: refs[k] for k in alive}


class AutomaticCollections(unittest.TestCase):
    def test_cycles_made_in_a_loop_are_freed(self):
        # Many more than any threshold: the automatic collections keep up.
        dead = []
        for i in range(30000):
            node = [i]
            node.append(node)
            if i % 100 == 0:
                node = Node(i)
                node.link = [node]
                dead.append(weakref.ref(node))
        node = None
        self.assertLess(count_alive(dead), len(dead))
        gc.collect()
        self.assertEqual(count_alive(dead), 0)

    def test_kept_containers_stay_whole(self):
        kept = [[i, {'i': i, 'l': [i]}, {i}, (i, [i])] for i in range(20000)]
        gc.collect()
        for i, (a, b, c, d) in enumerate(kept):
            if (a, b, c, d) != (i, {'i': i, 'l': [i]}, {i}, (i, [i])):
                self.fail(i)


if __name__ == '__main__':
    unittest.main()
