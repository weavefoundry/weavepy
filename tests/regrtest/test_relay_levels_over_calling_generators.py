"""`for x in inner: yield x` loops, nested, over a generator that calls:
the levels between it and the consumer rest while it runs."""
import sys
import traceback
import unittest
import weakref

LOOPS = 300


def twice(v):
    try:
        return v * 2
    except TypeError:
        return None


def calling(n, f=twice):
    for i in range(n):
        yield f(i)


def relay(g):
    for x in g:
        yield x


def between(g):
    yield "first"
    for x in g:
        yield x
    yield "last"


def final(g):
    x = None
    for x in g:
        yield x
    yield ("final", x)


def orelse(g):
    for x in g:
        yield x
    else:
        yield "else"


class Node:
    def __init__(self, value, kids=()):
        self.value = value
        self.kids = kids

    def get(self):
        try:
            return self.value + 0
        except TypeError:
            return self.value

    def __iter__(self):
        yield self.get()
        for kid in self.kids:
            for x in kid:
                yield x

    def post(self):
        for kid in self.kids:
            for x in kid.post():
                yield x
        yield self.get()


def build(depth, fan, counter):
    v = counter[0]
    counter[0] += 1
    kids = [build(depth - 1, fan, counter) for _ in range(fan)] if depth else []
    return Node(v, kids)


class Values(unittest.TestCase):
    def test_levels(self):
        want = [0, 2, 4, 6]
        for _ in range(LOOPS):
            self.assertEqual([x for x in relay(calling(4))], want)
            self.assertEqual([x for x in relay(relay(relay(calling(4))))],
                             want)
            self.assertEqual([x for x in between(between(calling(4)))],
                             ["first", "first"] + want + ["last", "last"])
            self.assertEqual([x for x in final(final(calling(2)))],
                             [0, 2, ("final", 2), ("final", ("final", 2))])
            self.assertEqual([x for x in orelse(relay(orelse(calling(1))))],
                             [0, "else", "else"])

    def test_empty(self):
        for _ in range(LOOPS):
            self.assertEqual([x for x in relay(relay(calling(0)))], [])
            self.assertEqual([x for x in final(relay(calling(0)))],
                             [("final", None)])

    def test_trees(self):
        tree = build(4, 2, [0])
        want = list(range(31))
        for _ in range(LOOPS // 10):
            self.assertEqual([x for x in tree], want)
            self.assertEqual(sorted(x for x in tree.post()), want)
            self.assertEqual(sum(tree), 465)
            self.assertEqual(list(tree.post())[-1], 0)

    def test_deeper_than_the_room(self):
        for _ in range(20):
            g = calling(3)
            for _ in range(70):
                g = relay(g)
            self.assertEqual([x for x in g], [0, 2, 4])

    def test_relay_over_yield_from(self):
        def walk(n):
            if n:
                yield from walk(n - 1)
            yield twice(n)

        for _ in range(LOOPS):
            self.assertEqual([x for x in relay(between(walk(4)))],
                             ["first", 0, 2, 4, 6, 8, "last"])

    def test_yield_from_over_relay(self):
        def outer(g):
            yield from relay(g)
            yield from relay(calling(2))

        for _ in range(LOOPS):
            self.assertEqual([x for x in outer(calling(2))], [0, 2, 0, 2])

    def test_mixed_inner_kinds(self):
        def cheap(n):
            for i in range(n):
                yield i

        for i in range(LOOPS):
            src = (calling, cheap)[i % 2](3)
            self.assertEqual([x for x in relay(between(src))],
                             ["first"] + [k * (2 - i % 2) for k in range(3)]
                             + ["last"])


class Seen(unittest.TestCase):
    def test_loop_names(self):
        for _ in range(LOOPS):
            a = calling(3)
            b = between(a)
            c = relay(b)
            got = []
            for x in c:
                got.append((x, b.gi_frame.f_locals.get("x"),
                            c.gi_frame.f_locals["x"]))
                if x == 2:
                    break
            self.assertEqual(got, [("first", None, "first"), (0, 0, 0),
                                   (2, 2, 2)])

    def test_running_flags(self):
        seen = []

        def look(i):
            seen.append([g.gi_running for g in chain])
            return i

        for _ in range(LOOPS):
            seen.clear()
            a = calling(2, look)
            b = relay(a)
            c = relay(b)
            chain = [a, b, c]
            self.assertEqual([x for x in c], [0, 1])
            self.assertEqual(seen, [[True] * 3] * 2)
            self.assertEqual([g.gi_running for g in chain], [False] * 3)

    def test_frames_from_inside(self):
        def up(i):
            f, names = sys._getframe(1), []
            while f is not None and f.f_code.co_name != "consume":
                names.append((f.f_code.co_name, f.f_lineno > 0))
                f = f.f_back
            return names

        def consume():
            return [x for x in between(relay(relay(calling(2, up))))]

        row = [(n, True) for n in ("calling", "relay", "relay", "between")]
        for _ in range(LOOPS):
            self.assertEqual(consume(), ["first", row, row, "last"])

    def test_reentry(self):
        def again(i):
            try:
                next(box[0])
            except ValueError as e:
                return str(e)

        box = []
        for _ in range(LOOPS):
            box[:] = [relay(relay(calling(2, again)))]
            self.assertEqual([x for x in box[0]],
                             ["generator already executing"] * 2)

    def test_displaced_values_die_on_time(self):
        class V:
            pass

        refs = []

        def make(i):
            v = V()
            refs.append(weakref.ref(v))
            return v

        for _ in range(LOOPS):
            refs.clear()
            alive = []
            for x in relay(relay(calling(3, make))):
                alive.append([r() is not None for r in refs])
            self.assertEqual(alive[0], [True])
            self.assertTrue(alive[2][2])
            del x
            self.assertEqual([r() for r in refs], [None] * 3)


class Noted:
    log = []

    def __init__(self, name):
        self.name = name

    def __del__(self):
        self.log.append(self.name)


def take(items):
    try:
        return items.pop()
    except IndexError:
        return None


def pops(items):
    while items:
        yield items.pop()


def takes(items):
    while items:
        yield take(items)


class Finalizers(unittest.TestCase):
    """A displaced item's `__del__` runs before the next item arrives."""

    def check(self, wrap):
        log = Noted.log
        for i in range(LOOPS * 2):
            items = [Noted(3), Noted(2), Noted(1), Noted(0)]
            del log[:]
            seen = []
            for x in wrap(items):
                seen.append((x.name, list(log)))
                del x
            self.assertEqual(seen, [(0, []), (1, [0]), (2, [0, 1]),
                                    (3, [0, 1, 2])], i)
            self.assertEqual(log, [0, 1, 2, 3], i)

    def test_one_level(self):
        self.check(lambda items: relay(pops(items)))
        self.check(lambda items: relay(takes(items)))

    def test_levels(self):
        self.check(lambda items: relay(relay(relay(pops(items)))))
        self.check(lambda items: relay(relay(relay(takes(items)))))

    def test_mixed_with_yield_from(self):
        def through(g):
            yield from g

        self.check(lambda items: relay(through(takes(items))))
        self.check(lambda items: through(relay(pops(items))))

    def test_nested_loops(self):
        def nested(gens):
            for g in gens:
                for x in g:
                    yield x

        self.check(lambda items: nested([pops(items)]))
        self.check(lambda items: nested([takes(items)]))
        self.check(lambda items: (x for x in relay(takes(items))))


class Broken(unittest.TestCase):
    def test_raise_at_the_bottom(self):
        def bad(i):
            if i == 2:
                raise KeyError(i)
            return i

        for _ in range(LOOPS):
            got = []
            g = between(relay(calling(5, bad)))
            try:
                for x in g:
                    got.append(x)
            except KeyError as e:
                names = [f.name for f in traceback.extract_tb(
                    e.__traceback__)]
                self.assertEqual(names[1:],
                                 ["between", "relay", "calling", "bad"])
            else:
                self.fail("no error")
            self.assertEqual(got, ["first", 0, 1])
            self.assertEqual(list(g), [])

    def test_caught_between(self):
        def bad(i):
            if i == 1:
                raise KeyError(i)
            return i

        def guard(g):
            try:
                for x in g:
                    yield x
            except KeyError as e:
                yield ("caught", e.args[0])
            finally:
                log.append("done")

        log = []
        for _ in range(LOOPS):
            log.clear()
            self.assertEqual(
                [x for x in relay(guard(relay(calling(4, bad))))],
                [0, ("caught", 1)])
            self.assertEqual(log, ["done"])

    def test_throw_and_close_reach_the_outer_level(self):
        log = []

        def lv(g, name):
            try:
                for x in g:
                    yield x
            except LookupError:
                log.append(name)
                yield "got"
            finally:
                log.append("-" + name)

        for _ in range(LOOPS):
            log.clear()
            g = lv(lv(calling(5), "in"), "out")
            for x in g:
                if x == 2:
                    break
            self.assertEqual(g.throw(LookupError()), "got")
            self.assertEqual(log, ["out"])
            g.close()
            # (The outer frame's end releases the inner generator.)
            self.assertEqual(log, ["out", "-out", "-in"])

    def test_left_and_taken_up_again(self):
        for _ in range(LOOPS):
            inner = calling(6)
            g = relay(relay(inner))
            for x in g:
                if x == 4:
                    break
            self.assertEqual(next(inner), 6)
            self.assertEqual([x for x in g], [8, 10])

    def test_inner_finished_by_another(self):
        for _ in range(LOOPS):
            inner = calling(3)
            g = between(relay(inner))
            self.assertEqual([next(g), next(g)], ["first", 0])
            self.assertEqual(list(inner), [2, 4])
            self.assertEqual([x for x in g], ["last"])

    def test_recursion_error(self):
        def forever(n):
            for x in forever(twice(n)):
                yield x

        for _ in range(3):
            with self.assertRaises(RecursionError):
                for x in forever(1):
                    pass
            self.assertEqual([x for x in relay(calling(2))], [0, 2])

    def test_traced_part_way(self):
        def tracer(frame, event, arg):
            events.append(frame.f_code.co_name)

        events = []
        for _ in range(50):
            g = relay(relay(calling(4)))
            got = []
            events.clear()
            old = sys.gettrace()
            try:
                for x in g:
                    got.append(x)
                    if x == 2:
                        sys.settrace(tracer)
            finally:
                sys.settrace(old)
            self.assertEqual(got, [0, 2, 4, 6])
            self.assertIn("twice", events)
            self.assertIn("relay", events)


if __name__ == "__main__":
    unittest.main()
