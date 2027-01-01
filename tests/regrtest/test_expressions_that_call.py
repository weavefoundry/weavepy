"""Generator expressions whose bodies call Python functions, handed straight
to their consumers in hot functions: results, what the callees see of the
frames around them, errors, tracebacks, early ends, and recursion."""

import gc
import sys
import traceback
import unittest
import weakref

ROUNDS = 400


class Node:
    def __init__(self, depth, width):
        self.kids = [Node(depth - 1, width) for _ in range(width)] if depth else []
        self.name = "n%d" % depth

    def size(self):
        return 1 + sum(k.size() for k in self.kids)

    def depth(self):
        return 1 + max((k.depth() for k in self.kids), default=0)

    def has(self, other):
        return self is other or any(k.has(other) for k in self.kids)

    def full(self):
        return bool(self.name) and all(k.full() for k in self.kids)

    def text(self):
        return self.name + "(" + "".join(k.text() for k in self.kids) + ")"

    def names(self):
        return sorted(set(k.name for k in self.kids) | {self.name})

    def table(self):
        return dict((i, k.table()) for i, k in enumerate(self.kids))

    def flat(self):
        return [self.name] + sum((k.flat() for k in self.kids), [])

    def listed(self):
        return list(k.listed() for k in self.kids)

    def packed(self):
        return tuple(k.packed() for k in self.kids)


def add(x, k=1):
    if x is None:
        raise ValueError("none")
    for _ in ():
        pass
    return x + k


def caller_names(n):
    frame = sys._getframe(1)
    out = []
    for _ in range(n):
        out.append((frame.f_code.co_name, frame.f_lineno - frame.f_code.co_firstlineno))
        frame = frame.f_back
    return tuple(out)


def same(x):
    return x


class Consumers(unittest.TestCase):
    def test_recursion(self):
        root = Node(3, 3)
        last = root.kids[-1].kids[-1].kids[-1]
        for _ in range(ROUNDS // 4):
            self.assertEqual(root.size(), 40)
            self.assertEqual(root.depth(), 4)
            self.assertTrue(root.has(last))
            self.assertFalse(root.has(None))
            self.assertTrue(root.full())
            self.assertEqual(len(root.text()), 40 * 4)
            self.assertEqual(root.names(), ["n2", "n3"])
            self.assertEqual(len(root.flat()), 40)
            self.assertEqual(root.table()[2][1], {0: {}, 1: {}, 2: {}})
            self.assertEqual(root.listed()[0], [[[], [], []]] * 3)
            self.assertEqual(root.packed()[0], (((), (), ()),) * 3)

    def test_every_consumer(self):
        def run(xs, k):
            return (
                sum(add(x, k) for x in xs),
                sum((add(x, k) for x in xs), 10),
                sum((add(x, k) for x in xs), start=10),
                sum((add(x, k) for x in xs), 0.5),
                min(add(x, k) for x in xs),
                max((add(x, k) for x in xs), default=None),
                sorted(add(x, k) for x in xs),
                sorted((add(x, k) for x in xs), reverse=True),
                set(add(x, k) for x in xs),
                frozenset(add(x, k=k) for x in xs),
                dict((x, add(x, k)) for x in xs),
                list(add(x, k) for x in xs if add(x)),
                tuple(add(add(x), k) for x in xs),
                any(add(x, k) == 5 for x in xs),
                all(add(x, k) for x in xs),
                ",".join(str(add(x, k)) for x in xs),
            )

        want = (
            12, 22, 22, 12.5, 2, 5, [2, 2, 3, 5], [5, 3, 2, 2], {2, 3, 5},
            frozenset({2, 3, 5}), {3: 5, 1: 3, 0: 2}, [5, 3, 2, 2],
            (6, 4, 3, 3), True, True, "5,3,2,2",
        )
        for _ in range(ROUNDS):
            self.assertEqual(run([3, 1, 0, 0], 2), want)
        self.assertEqual(run((3, 1, 0, 0), 2), want)
        with self.assertRaises(ValueError):
            run([], 2)

    def test_heap_values(self):
        def pick(x):
            return x if x % 3 else str(x)

        def run(n):
            return (
                set(pick(x) for x in range(n)),
                [v for v in tuple(pick(x) for x in range(n))],
                dict((pick(x), [x]) for x in range(n)),
                "".join(str(pick(x)) for x in range(n)),
            )

        for _ in range(ROUNDS):
            a, b, c, d = run(7)
            self.assertEqual(a, {"0", 1, 2, "3", 4, 5, "6"})
            self.assertEqual(b, ["0", 1, 2, "3", 4, 5, "6"])
            self.assertEqual(c["3"], [3])
            self.assertEqual(d, "0123456")

    def test_unusual_values_partway(self):
        # Values the consumer can't take later: it must see them in turn.
        class Odd:
            def __init__(self, n, log):
                self.n, self.log = n, log

            def __radd__(self, other):
                self.log.append(("add", self.n))
                return other + self.n

            def __hash__(self):
                self.log.append(("hash", self.n))
                return hash(self.n)

            def __eq__(self, other):
                return self is other

        def make(x, log):
            log.append(("make", x))
            return Odd(x, log) if x > 1 else x

        for _ in range(ROUNDS):
            log = []
            self.assertEqual(sum(make(x, log) for x in range(4)), 6)
            self.assertEqual(log, [
                ("make", 0), ("make", 1), ("make", 2), ("add", 2),
                ("make", 3), ("add", 3)])
            log = []
            self.assertEqual(len(set(make(x, log) for x in range(4))), 4)
            self.assertEqual(log, [
                ("make", 0), ("make", 1), ("make", 2), ("hash", 2),
                ("make", 3), ("hash", 3)])

    def test_errors_that_come_before_the_body(self):
        log = []

        def note(x):
            log.append(x)
            return x

        for _ in range(ROUNDS):
            with self.assertRaises(TypeError):
                sum((note(x) for x in (1, 2)), "")
            with self.assertRaises(TypeError):
                max((note(x) for x in (1, 2)), 5)
            with self.assertRaises(TypeError):
                sorted((note(x) for x in (1, 2)), None)
        self.assertEqual(log, [])


class Frames(unittest.TestCase):
    def test_what_a_callee_sees(self):
        def look(x):
            seen.append(caller_names(3))
            return x

        def any_of(xs):
            return any(look(x) for x in xs)

        def list_of(xs):
            return list(look(x) for x in xs)

        def sum_of(xs):
            return sum(look(x) for x in xs)

        def join_of(xs):
            return "".join(look(x) for x in xs)

        def max_of(xs):
            return max((look(x) for x in xs), default=0)

        for _ in range(ROUNDS):
            for f, xs in ((any_of, (0, 0)), (list_of, (1, 2)), (sum_of, (1, 2)),
                          (join_of, ("a", "b")), (max_of, (1, 2))):
                seen = []
                f(xs)
                self.assertEqual(
                    seen, [(("look", 1), ("<genexpr>", 0), (f.__name__, 1))] * 2)

    def test_now_and_then(self):
        # Callees that look at the frames only once in a while: most bodies
        # never have a frame.
        def maybe(x, at):
            if x == at:
                return sys._getframe(1).f_locals["x"] + sys._getframe(2).f_locals["k"]
            return x

        def sum_of(xs, k, at):
            return sum(maybe(x, at) for x in xs)

        def set_of(xs, k, at):
            return set(maybe(x, at) for x in xs)

        def all_of(xs, k, at):
            return all(maybe(x, at) < 1000 for x in xs)

        def dict_of(xs, k, at):
            return dict((x, maybe(x, at)) for x in xs)

        for i in range(ROUNDS * 4):
            at = i % 64
            extra = 100 if at < 4 else 0
            xs = [0, 1, 2, 3]
            self.assertEqual(sum_of(xs, 100, at), 6 + extra)
            self.assertEqual(
                set_of(xs, 100, at), {x + 100 if x == at else x for x in xs})
            self.assertTrue(all_of(xs, 100, at))
            self.assertEqual(
                dict_of(xs, 100, at),
                {x: x + 100 if x == at else x for x in xs})
            if at < 4:
                self.assertFalse(all_of(xs, 2000, at))

    def test_line_of_a_call_over_lines(self):
        def line(x):
            return sys._getframe(2).f_lineno - sys._getframe(2).f_code.co_firstlineno

        def run(xs):
            return max(
                (line(x)
                 for x in xs),
                default=None,
            )

        for _ in range(ROUNDS):
            self.assertEqual(run([1]), 1)


class Raises(unittest.TestCase):
    def test_raise_and_traceback(self):
        def sum_of(xs):
            return sum(add(x) for x in xs)

        def any_of(xs):
            return any(add(x) > 9 for x in xs)

        def join_of(xs):
            return "".join(str(add(x)) for x in xs)

        def sorted_of(xs):
            try:
                return sorted((add(x) for x in xs), reverse=True)
            except ValueError as e:
                return [f.name for f in traceback.extract_tb(e.__traceback__)]

        for i in range(ROUNDS * 2):
            bad = i % 16 == 15
            xs = [1, None, 3] if bad else [1, 2, 3]
            for f, want in ((sum_of, 9), (any_of, False), (join_of, "234")):
                if not bad:
                    self.assertEqual(f(xs), want)
                    continue
                names = []
                try:
                    f(xs)
                except ValueError as e:
                    names = [t.name for t in traceback.extract_tb(e.__traceback__)]
                self.assertEqual(names[1:], [f.__name__, "<genexpr>", "add"])
            self.assertEqual(
                sorted_of(xs),
                ["sorted_of", "<genexpr>", "add"] if bad else [4, 3, 2])

    def test_stop_iteration(self):
        def stop(x, at):
            if x == at:
                raise StopIteration(x)
            return x

        def sum_of(xs, at):
            return sum(stop(x, at) for x in xs)

        def list_of(xs, at):
            return list(stop(x, at) for x in xs)

        for i in range(ROUNDS * 2):
            at = i % 32
            for f in (sum_of, list_of):
                if at < 3:
                    with self.assertRaisesRegex(
                            RuntimeError, "generator raised StopIteration") as cm:
                        f([0, 1, 2], at)
                    self.assertIsInstance(cm.exception.__cause__, StopIteration)
                else:
                    f([0, 1, 2], at)

    def test_caught_inside(self):
        def safe(x):
            try:
                return add(x)
            except ValueError:
                return 0

        def run(xs):
            return sum(safe(x) for x in xs), any(safe(x) > 3 for x in xs)

        for _ in range(ROUNDS):
            self.assertEqual(run([1, None, 3]), (6, True))

    def test_deep(self):
        chain = Node(0, 0)
        for _ in range(150):
            up = Node(0, 0)
            up.kids = [chain]
            chain = up
        for _ in range(20):
            self.assertEqual(chain.size(), 151)
            self.assertEqual(chain.depth(), 151)
            self.assertEqual(len(chain.flat()), 151)
        for _ in range(200000):
            up = Node(0, 0)
            up.kids = [chain]
            chain = up
            if _ > sys.getrecursionlimit():
                break
        for f in (chain.size, chain.depth, chain.full):
            with self.assertRaises(RecursionError):
                f()
        while chain.kids:
            chain = chain.kids.pop()


class Lifetimes(unittest.TestCase):
    def test_early_end_releases(self):
        class Item:
            pass

        def first(items, at):
            return any(same(x) is at for x in items)

        for _ in range(ROUNDS):
            items = [Item() for _ in range(4)]
            refs = [weakref.ref(x) for x in items]
            self.assertTrue(first(iter(items), items[1]))
            del items
            gc.collect(0)
            self.assertEqual([r() for r in refs], [None] * 4)

    def test_collect_during_the_body(self):
        def collect(x):
            if x == 2:
                gc.collect()
            return [x]

        def run(xs):
            return (list(collect(x) for x in xs), dict((x, collect(x)) for x in xs),
                    sorted(collect(x) for x in xs))

        for _ in range(ROUNDS // 8):
            a, b, c = run([3, 2, 1])
            self.assertEqual(a, [[3], [2], [1]])
            self.assertEqual(b, {3: [3], 2: [2], 1: [1]})
            self.assertEqual(c, [[1], [2], [3]])

    def test_changing_the_source(self):
        def grow(xs, x):
            if len(xs) < 8:
                xs.append(x + 10)
            return x

        def run(xs):
            return sum(grow(xs, x) for x in xs)

        for _ in range(ROUNDS):
            xs = [1, 2]
            self.assertEqual(run(xs), sum(xs))
            self.assertEqual(len(xs), 8)

    def test_rebinding_the_callee(self):
        def one(x):
            return 1

        def two(x):
            nonlocal f
            f = one
            return 2

        def run(xs):
            return sum(f(x) for x in xs)

        for i in range(ROUNDS):
            f = two if i % 8 == 0 else one
            self.assertEqual(run([1, 2, 3]), 4 if i % 8 == 0 else 3)

    def test_inside_a_generator(self):
        def rows(table):
            for row in table:
                yield sum(add(x) for x in row), any(add(x) > 3 for x in row)

        table = [[1, 2], [3], []]
        for _ in range(ROUNDS):
            self.assertEqual(list(rows(table)), [(5, False), (4, True), (0, False)])


class Pair:
    def __init__(self, x):
        self.x = x

    def __getitem__(self, i):
        for _ in ():
            pass
        if i == 9:
            raise IndexError(i)
        return self.x + i

    def __repr__(self):
        return "P" + str(self.x)

    def __format__(self, spec):
        for _ in ():
            pass
        return "<" + str(self.x) + spec + ">"


class MoreConsumers(unittest.TestCase):
    def test_next(self):
        def first(xs, k):
            return next((add(x) for x in xs if add(x) > k), None)

        def plain(xs):
            return next(x for x in xs if x)

        def owned(xs):
            return next((str(x) + "!" for x in xs if x > 1), "none")

        def small(xs):
            return next((x for x in xs), 7)

        for _ in range(ROUNDS):
            self.assertEqual(first([1, 2, 3], 2), 3)
            self.assertIsNone(first([1, 2, 3], 9))
            self.assertEqual(plain((0, 0, "a")), "a")
            self.assertEqual(owned([1, 2]), "2!")
            self.assertEqual(owned([1]), "none")
            self.assertEqual(small([]), 7)
            self.assertEqual(small([None]), None)
        for _ in range(ROUNDS // 4):
            with self.assertRaises(StopIteration) as cm:
                plain([])
            self.assertIsNone(cm.exception.value)
            with self.assertRaises(ValueError):
                first([0, None], 5)

    def test_next_takes_one(self):
        def run(it):
            return next((add(x) for x in it), None), next((x for x in it), None)

        for _ in range(ROUNDS):
            it = iter([1, 2, 3])
            self.assertEqual(run(it), (2, 2))
            self.assertEqual(list(it), [3])

    def test_next_of_a_body_that_stops(self):
        def stop(x):
            if x > 1:
                raise StopIteration(x)
            return x

        def run(xs):
            return next((x for x in xs if stop(x) > 0), None)

        for i in range(ROUNDS):
            if i % 16:
                self.assertEqual(run([0, 1, 2]), 1)
            else:
                try:
                    run([0, 2])
                except RuntimeError as e:
                    self.assertIsInstance(e.__cause__, StopIteration)
                else:
                    self.fail("no error")

    def test_next_in_frames(self):
        def see(x):
            return caller_names(3)[1:]

        def run(xs):
            return next((see(x) for x in xs), None)

        for _ in range(ROUNDS):
            self.assertEqual([n for n, _ in run([1])], ["<genexpr>", "run"])

    def test_next_releases(self):
        class Box:
            pass

        def run(xs):
            return next((b for b in xs if same(b) is not None), None)

        for _ in range(ROUNDS):
            box = Box()
            ref = weakref.ref(box)
            self.assertIs(run([None, box]), box)
            del box
            gc.collect(0)
            self.assertIsNone(ref())

    def test_star_arguments(self):
        def count(*args, **kwargs):
            return args, kwargs

        def run(xs):
            return (
                count(*(add(x) for x in xs)),
                count(0, *(add(x) for x in xs)),
                count(*(add(x) for x in xs), 9, k=1),
                count(*(x for x in xs), **{"a": 1}),
                [*(add(x) for x in xs)],
                [0, *(add(x) for x in xs), 9],
                (*(x for x in xs),),
            )

        want = (
            ((2, 3), {}), ((0, 2, 3), {}), ((2, 3, 9), {"k": 1}),
            ((1, 2), {"a": 1}), [2, 3], [0, 2, 3, 9], (1, 2),
        )
        for _ in range(ROUNDS):
            self.assertEqual(run([1, 2]), want)
        with self.assertRaises(ValueError):
            run([1, None])

    def test_keys_called_between_values(self):
        log = []

        def value(x):
            log.append(x)
            return x

        def key(x):
            log.append(-x)
            return -x

        def run(xs):
            k = key
            return (
                max((value(x) for x in xs), key=key),
                min((value(x) for x in xs), key=k),
                sorted((value(x) for x in xs), key=k),
                max((x for x in xs), key=lambda x: key(x)),
            )

        for _ in range(ROUNDS):
            log.clear()
            self.assertEqual(run([1, 2]), (1, 2, [2, 1], 1))
            self.assertEqual(
                log, [1, -1, 2, -2, 1, -1, 2, -2, 1, 2, -1, -2, -1, -2]
            )

    def test_a_key_that_raises_first(self):
        def key(x):
            raise KeyError(x)

        def run(xs, k):
            return max((10 // x for x in xs), key=k)

        for i in range(ROUNDS):
            self.assertEqual(run([1, 2], same), 10)
            if i % 8 == 0:
                with self.assertRaises(KeyError):
                    run([1, 0], key)
                with self.assertRaises(ZeroDivisionError):
                    run([1, 0], same)

    def test_arguments_loaded_after(self):
        seen = []

        def note(x):
            seen.append(x)
            return x

        def run(xs, set_it):
            if set_it:
                start = 5
            return sum((note(x) for x in xs), start)

        def keyed(xs, set_it):
            if set_it:
                k = same
            return sorted((note(x) for x in xs), key=k)

        for i in range(ROUNDS):
            self.assertEqual(run([1, 2], True), 8)
            self.assertEqual(keyed([2, 1], True), [1, 2])
            seen.clear()
            if i % 8 == 0:
                with self.assertRaises(UnboundLocalError):
                    run([1, 2], False)
                with self.assertRaises(UnboundLocalError):
                    keyed([1, 2], False)
                self.assertEqual(seen, [])

    def test_folds_of_modules(self):
        import math
        from collections import deque

        def run(xs):
            return (
                math.fsum(add(x) for x in xs),
                math.prod(add(x) for x in xs),
                list(deque(add(x) for x in xs)),
                bytes(add(x) for x in xs),
            )

        for _ in range(ROUNDS):
            self.assertEqual(run([1, 2]), (5.0, 6, [2, 3], b"\x02\x03"))
        with self.assertRaises(ValueError):
            run([1, None])

    def test_every_source(self):
        def total(it):
            return sum(add(x) for x in it)

        def pairs(it):
            return ",".join(f"{i}={same(c)}" for i, c in enumerate(it))

        sources = [
            [1, 2], (1, 2), range(1, 3), {1, 2}, frozenset([1, 2]),
            {1: 0, 2: 0}, {1: 0, 2: 0}.keys(), {3: 1, 4: 2}.values(),
            b"\x01\x02", bytearray(b"\x01\x02"),
        ]
        makers = [
            lambda: reversed([2, 1]), lambda: map(int, "12"),
            lambda: filter(None, [1, 0, 2]), lambda: iter([1, 2]),
            lambda: (x for x in [1, 2]), lambda: map(same, [1, 2]),
            lambda: map(abs, [-1, -2]),
        ]
        for make in makers + [lambda s=s: s for s in sources]:
            for _ in range(60):
                self.assertEqual(total(make()), 5)
                self.assertEqual(len(pairs(make()).split(",")), 2)
        for _ in range(ROUNDS):
            self.assertEqual(pairs("ab"), "0=a,1=b")
            self.assertEqual(pairs({"a": 1}), "0=a")
            self.assertEqual(total(zip()), 0)

    def test_a_source_that_changes(self):
        def run(it, act):
            return list(act(x) for x in it)

        for _ in range(ROUNDS // 8):
            for _ in range(8):
                self.assertEqual(run({1: 0, 2: 0}, same), [1, 2])
            d = {1: 0, 2: 0}
            with self.assertRaises(RuntimeError):
                run(d, lambda x: d.setdefault(x + 10, 0))
            s = {1, 2}
            with self.assertRaises(RuntimeError):
                run(s, lambda x: s.add(x + 10))
            xs = [1, 2]
            self.assertEqual(
                run(xs, lambda x: x < 5 and xs.append(x + 2)),
                [None] * 4 + [False] * 2,
            )

    def test_texts(self):
        def run(ps, d):
            return (
                ",".join(repr(p) for p in ps),
                ",".join(f"{p}" for p in ps),
                ",".join(f"{p!r}:{p:x}" for p in ps),
                ",".join(f"{k}={v!r}" for k, v in d.items()),
                ",".join(f"{k:>3}{v:04.1f}" for k, v in d.items()),
            )

        ps, d = [Pair(1), Pair(2)], {"a": 1.5, "b": 2}
        for _ in range(ROUNDS):
            self.assertEqual(
                run(ps, d),
                ("P1,P2", "<1>,<2>", "P1:<1x>,P2:<2x>", "a=1.5,b=2",
                 "  a01.5,  b02.0"),
            )

    def test_subscripts(self):
        def run(ps, i):
            return sum(p[i] for p in ps)

        ps = [Pair(1), Pair(2)]
        for _ in range(ROUNDS):
            self.assertEqual(run(ps, 3), 9)
            self.assertEqual(run([[1, 2], (3, 4)], 1), 6)
        for _ in range(20):
            with self.assertRaises(IndexError):
                run(ps, 9)
            self.assertEqual(run(ps, 0), 3)


class Adapters(unittest.TestCase):
    """map() and filter() of Python callbacks, drained by built-ins."""

    def test_drains(self):
        def odd(x):
            for _ in ():
                pass
            return x % 2

        class Adder:
            k = 2

            def add(self, x):
                for _ in ():
                    pass
                return x + self.k

        bound = Adder().add

        def run(xs):
            return (
                sum(map(add, xs)), list(map(add, xs)), tuple(map(bound, xs)),
                list(filter(odd, xs)), sum(filter(odd, xs)), set(map(add, xs)),
                sorted(map(bound, xs), reverse=True), max(map(add, xs)),
                list(filter(bound, xs)), list(map(add, map(add, xs))),
                ",".join(map(str, map(add, xs))),
            )

        want = (
            9, [2, 3, 4], (3, 4, 5), [1, 3], 4, {2, 3, 4}, [5, 4, 3], 4,
            [1, 2, 3], [3, 4, 5], "2,3,4",
        )
        for _ in range(ROUNDS):
            self.assertEqual(run([1, 2, 3]), want)
            self.assertEqual(run((1, 2, 3)), want)
            self.assertEqual(run(range(1, 4)), want)

    def test_ends(self):
        def stop(x):
            for _ in ():
                pass
            if x == 3:
                raise StopIteration
            if x == 5:
                raise KeyError(x)
            return x

        def run(xs):
            m = map(stop, xs)
            return list(m), list(m), sum(filter(stop, [1, 3, 4]))

        for _ in range(ROUNDS):
            self.assertEqual(run([1, 3, 4]), ([1], [4], 1))
            xs = [1, 2]
            m = map(stop, xs)
            self.assertEqual(list(m), [1, 2])
            xs.append(7)
            self.assertEqual(list(m), [])
        for _ in range(20):
            m = map(stop, [1, 5, 2])
            with self.assertRaises(KeyError):
                list(m)
            self.assertEqual(sum(m), 2)

    def test_sources_that_grow_and_recursion(self):
        def grow(x):
            if x < 4:
                xs.append(x + 2)
            return x

        def size(node):
            return 1 + sum(map(size, node))

        tree = [[[], []], [[], [[]]]]
        for _ in range(ROUNDS):
            xs = [1, 2]
            self.assertEqual(list(map(grow, xs)), [1, 2, 3, 4, 5])
            self.assertEqual(size(tree), 8)

    def test_an_adapter_stepped_by_its_own_callback(self):
        def step(x):
            return x + next(m, 0)

        for _ in range(ROUNDS):
            m = map(step, iter([1, 2, 3]))
            self.assertEqual(list(m), [6])


if __name__ == "__main__":
    unittest.main()
