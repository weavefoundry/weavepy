"""Recursive `yield from` walks: every level of a running chain, its
consumers, and what can interrupt one."""
import itertools
import sys
import traceback
import types
import unittest
import weakref

LOOPS = 400


class Node:
    def __init__(self, value, left=None, right=None):
        self.value = value
        self.left = left
        self.right = right

    def __iter__(self):
        if self.left:
            yield from self.left
        yield self.value
        if self.right:
            yield from self.right

    def walk(self):
        if self.left is not None:
            yield from self.left.walk()
        yield self.value
        if self.right is not None:
            yield from self.right.walk()

    def counted(self):
        n = 1
        if self.left is not None:
            n += yield from self.left.counted()
        yield self.value
        if self.right is not None:
            n += yield from self.right.counted()
        return n


class Sub(Node):
    def walk(self):
        yield ("s", self.value)
        yield from Node.walk(self)


class Falsy(Node):
    def __bool__(self):
        return False


class Sized(Node):
    def __len__(self):
        return self.value % 2


def build(lo, hi, classes=(Node,)):
    if lo >= hi:
        return None
    mid = (lo + hi) // 2
    cls = classes[mid % len(classes)]
    return cls(mid, build(lo, mid, classes), build(mid + 1, hi, classes))


def flatten(x):
    if isinstance(x, list):
        for y in x:
            yield from flatten(y)
    else:
        yield x


def drain(g):
    out = []
    try:
        while True:
            out.append(next(g))
    except StopIteration as e:
        return out, e.value


class Consumers(unittest.TestCase):
    def test_every_consumer(self):
        tree = build(0, 31)
        want = list(range(31))
        for _ in range(LOOPS):
            self.assertEqual(list(tree), want)
            self.assertEqual(list(tree.walk()), want)
            self.assertEqual(sum(tree), 465)
            self.assertEqual(sum(tree.walk()), 465)
            self.assertEqual(max(tree), 30)
            self.assertEqual(tuple(tree.walk()), tuple(want))
            self.assertEqual(set(tree.walk()), set(want))
            self.assertEqual([v for v in tree.walk()], want)
            self.assertEqual(sum(v * 2 for v in tree.walk()), 930)
            self.assertEqual({v: i for i, v in enumerate(tree.walk())},
                             dict(zip(want, want)))
            self.assertFalse(all(tree.walk()))
            self.assertTrue(any(tree.walk()))
            self.assertIn(17, tree.walk())
            a, b, *rest = tree.walk()
            self.assertEqual((a, b, rest), (0, 1, want[2:]))

    def test_next_and_short_walks(self):
        tree = build(0, 7)
        leaf = Node(5)
        for _ in range(LOOPS):
            g = tree.walk()
            self.assertEqual([next(g), next(g), next(g)], [0, 1, 2])
            self.assertEqual(list(g), [3, 4, 5, 6])
            self.assertEqual(next(g, "end"), "end")
            self.assertEqual(list(leaf.walk()), [5])
            self.assertEqual(sum(leaf), 5)

    def test_consumers_in_turn(self):
        tree = build(0, 15)
        for _ in range(LOOPS):
            g = tree.walk()
            first = next(g)
            two = list(itertools.islice(g, 2))
            for v in g:
                if v == 6:
                    break
            four = [x for x, _ in zip(g, range(2))]
            self.assertEqual((first, two, v, four), (0, [1, 2], 6, [7, 8]))
            self.assertEqual(sum(g), sum(range(10, 15)))

    def test_mixed_codes(self):
        tree = build(0, 15, (Node, Sub))
        want = list(range(15))
        nest = [1, [2, [3, [4]], 5], [[[6]]], []]
        for _ in range(LOOPS):
            got = list(tree.walk())
            self.assertEqual([x for x in got if type(x) is int], want)
            self.assertEqual(sum(1 for x in got if type(x) is tuple), 7)
            self.assertEqual(list(flatten(nest)), [1, 2, 3, 4, 5, 6])
            self.assertEqual(sum(flatten(nest)), 21)

    def test_returned_values(self):
        tree = build(0, 15)
        for _ in range(LOOPS):
            self.assertEqual(drain(tree.counted()), (list(range(15)), 15))

        def objs(n, log):
            if n:
                r = yield from objs(n - 1, log)
                log.append(r)
            yield n
            return [n]

        for _ in range(LOOPS):
            log = []
            self.assertEqual(drain(objs(4, log)), ([0, 1, 2, 3, 4], [4]))
            self.assertEqual(log, [[0], [1], [2], [3]])

    def test_dropped_return_value(self):
        dead = []

        class Loud:
            def __del__(self):
                dead.append(len(seen))

        def inner():
            yield 1
            return Loud()

        def outer():
            yield from inner()
            yield 2

        for _ in range(LOOPS):
            seen = []
            dead.clear()
            for v in outer():
                seen.append(v)
            self.assertEqual((seen, dead), ([1, 2], [1]))


class Truth(unittest.TestCase):
    def test_classes_in_turn(self):
        kinds = (Node, Falsy, Sized)
        tree = build(0, 15, kinds)

        def slow(n):
            if n is None:
                return []
            out = []
            for kid, after in ((n.left, False), (n.right, True)):
                if after:
                    out.append(n.value)
                if kid is None or type(kid) is Falsy:
                    continue
                if type(kid) is Sized and kid.value % 2 == 0:
                    continue
                out += slow(kid)
            return out

        want = slow(tree)
        for _ in range(LOOPS):
            self.assertEqual(list(tree), want)
            self.assertEqual(sum(tree), sum(want))

    def test_bool_and_len_added_later(self):
        class A(Node):
            pass

        class B(Node):
            pass

        tree = build(0, 15, (A, B))
        for _ in range(LOOPS):
            self.assertEqual(sum(tree), 105)
        A.__bool__ = lambda self: False
        for _ in range(LOOPS):
            got = list(tree)
            self.assertLess(len(got), 15)
            self.assertIn(tree.value, got)
        del A.__bool__
        self.assertEqual(sum(tree), 105)
        B.__len__ = lambda self: 0
        self.assertLess(len(list(tree)), 15)
        del B.__len__
        for _ in range(LOOPS):
            self.assertEqual(sum(tree), 105)


def deep(n, at_end):
    if n:
        yield from deep(n - 1, at_end)
    else:
        yield "bottom"
        yield at_end()
    yield n


class Interrupted(unittest.TestCase):
    def test_raise_deep(self):
        def bad():
            raise KeyError("deep")

        for i in range(LOOPS):
            for drive in (list, lambda g: [v for v in g], drain):
                try:
                    drive(deep(6, bad))
                except KeyError as e:
                    names = [f.name for f in traceback.extract_tb(
                        e.__traceback__)]
                    self.assertEqual(names.count("deep"), 7)
                    self.assertEqual(names[-1], "bad")
                else:
                    self.fail("no error")

    def test_raise_in_generator(self):
        def boom(n):
            if n:
                yield from boom(n - 1)
            yield n
            if n == 2:
                raise ValueError(n)

        for _ in range(LOOPS):
            got = []
            with self.assertRaises(ValueError):
                for v in boom(5):
                    got.append(v)
            self.assertEqual(got, [0, 1, 2])
            with self.assertRaises(ValueError):
                sum(boom(5))

    def test_handlers_and_finally(self):
        log = []

        def guarded(n):
            try:
                if n:
                    yield from guarded(n - 1)
                else:
                    yield 1
                    raise LookupError("x")
            except LookupError:
                log.append(("e", n))
                if n < 2:
                    raise
                yield "caught"
            else:
                log.append(("k", n))
            finally:
                log.append(("f", n))

        for _ in range(LOOPS):
            log.clear()
            self.assertEqual(list(guarded(4)), [1, "caught"])
            self.assertEqual(log, [("e", 0), ("f", 0), ("e", 1), ("f", 1),
                                   ("e", 2), ("f", 2), ("k", 3), ("f", 3),
                                   ("k", 4), ("f", 4)])

    def test_delegate_inside_a_handler(self):
        def leaf():
            yield sys.exc_info()[0]

        def outer():
            try:
                raise OSError("o")
            except OSError:
                yield from leaf()
                yield sys.exc_info()[0]
            yield sys.exc_info()[0]

        for _ in range(LOOPS):
            self.assertEqual(list(outer()), [OSError, OSError, None])
            g = outer()
            self.assertIs(next(g), OSError)
            self.assertIsNone(sys.exc_info()[0])

    def test_throw_and_close(self):
        log = []

        def lv(n):
            try:
                if n:
                    yield from lv(n - 1)
                else:
                    yield "a"
                    yield "b"
            except KeyError:
                log.append(n)
                if n == 0:
                    raise
                yield "k"
            finally:
                log.append(-n)
            yield ("after", n)

        for _ in range(LOOPS):
            log.clear()
            g = lv(3)
            self.assertEqual(next(g), "a")
            self.assertEqual(g.throw(KeyError()), "k")
            self.assertEqual(log, [0, 0, 1])
            self.assertEqual(next(g), ("after", 1))
            self.assertEqual(next(g), ("after", 2))
            g.close()
            self.assertEqual(log, [0, 0, 1, -1, -2, -3])
            self.assertEqual(list(g), [])

    def test_send(self):
        def echo(n):
            if n:
                return (yield from echo(n - 1)) + 1
            got = yield "ready"
            while got != "stop":
                got = yield got * 2
            return 10

        for _ in range(LOOPS):
            g = echo(5)
            self.assertEqual(next(g), "ready")
            self.assertEqual([g.send(i) for i in range(3)], [0, 2, 4])
            with self.assertRaises(StopIteration) as cm:
                g.send("stop")
            self.assertEqual(cm.exception.value, 15)

    def test_introspection(self):
        tree = build(0, 7)
        for _ in range(LOOPS):
            g = tree.walk()
            self.assertEqual(next(g), 0)
            depth, x = 0, g
            while x is not None:
                self.assertTrue(x.gi_suspended)
                self.assertFalse(x.gi_running)
                self.assertIsInstance(x.gi_frame, types.FrameType)
                x, depth = x.gi_yieldfrom, depth + 1
            self.assertEqual(depth, 3)
            self.assertEqual(list(g), [1, 2, 3, 4, 5, 6])
            self.assertIsNone(g.gi_frame)

    def test_frames_seen_while_running(self):
        def names(n):
            if n:
                yield from names(n - 1)
            f, out = sys._getframe(), []
            while f is not None and f.f_code.co_name == "names":
                out.append(f.f_locals["n"])
                f = f.f_back
            yield out

        want = [list(range(i, 5)) for i in range(5)]
        for _ in range(LOOPS):
            self.assertEqual(list(names(4)), want)

    def test_reentry(self):
        box = []

        def lv(n):
            if n:
                yield from lv(n - 1)
            else:
                try:
                    next(box[0])
                except ValueError as e:
                    yield str(e)
            yield n

        for _ in range(LOOPS):
            box[:] = [lv(3)]
            self.assertEqual(list(box[0]),
                             ["generator already executing", 0, 1, 2, 3])

    def test_shared_delegate(self):
        def src():
            yield from range(6)

        def two(a, b):
            yield from a
            yield from b

        for _ in range(LOOPS):
            g = src()
            self.assertEqual(next(g), 0)
            self.assertEqual(list(two(g, g)), [1, 2, 3, 4, 5])
            it = iter(src())
            x, y = two(it, ()), two(it, ())
            self.assertEqual([next(x), next(y), next(x), next(y)],
                             [0, 1, 2, 3])


class Depth(unittest.TestCase):
    def test_recursion_error_and_recovery(self):
        def forever(n):
            yield from forever(n + 1)

        for _ in range(5):
            for drive in (list, sum, next):
                with self.assertRaises(RecursionError):
                    drive(forever(0))
        # (The depth comes back every time.)
        for _ in range(LOOPS):
            self.assertEqual(sum(build(0, 63)), 1953)
        self.assertEqual(sum(1 for _ in deep(200, int)), 203)

    def test_depth_is_balanced(self):
        def down(n):
            return 0 if n == 0 else 1 + down(n - 1)

        tree = build(0, 255)
        for _ in range(40):
            g = tree.walk()
            for v in g:
                if v == 100:
                    break
            sum(tree.walk())
            list(tree)
            g.close()
        self.assertEqual(down(600), 600)


class Lifetime(unittest.TestCase):
    def test_abandoned(self):
        class Big:
            pass

        def hold(n, x):
            if n:
                yield from hold(n - 1, x)
            yield n

        for _ in range(LOOPS):
            x = Big()
            ref = weakref.ref(x)
            g = hold(5, x)
            next(g)
            next(g)
            del x
            self.assertIsNotNone(ref())
            del g
            self.assertIsNone(ref())

    def test_closed_on_release(self):
        log = []

        def lv(n):
            try:
                if n:
                    yield from lv(n - 1)
                yield n
            finally:
                log.append(n)

        for _ in range(LOOPS):
            log.clear()
            for v in lv(3):
                break
            del v
            self.assertEqual(log, [0, 1, 2, 3])

    def test_trace_function_mid_walk(self):
        tree = build(0, 15)
        calls = []

        def tracer(frame, event, arg):
            calls.append(event)
            return None

        for _ in range(50):
            g = tree.walk()
            next(g)
            old = sys.gettrace()
            sys.settrace(tracer)
            try:
                rest = list(g)
            finally:
                sys.settrace(old)
            self.assertEqual(rest, list(range(1, 15)))
            self.assertIn("call", calls)


if __name__ == "__main__":
    unittest.main()
