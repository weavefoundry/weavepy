"""`for x in inner(): yield x`, a generator that only passes another
generator's items on, once the code is hot: each item arrives once and in
order however deep the generators nest, the loop's name holds the last
item, the outer generator ends when the inner one does (and discards its
return value), an inner generator that raises, is shared, is closed, or
is the outer one itself behaves as it does on a first run, and what the
loop's name held dies when the next item replaces it."""
import gc
import unittest
import weakref

SIZES = (2, 300, 6000)
LOG = []


class Noted:
    def __init__(self, name):
        self.name = name

    def __del__(self):
        LOG.append(self.name)


def items(xs):
    for x in xs:
        yield x


def count(n):
    i = 0
    while i < n:
        yield i
        i += 1


def passes(it):
    for x in it:
        yield x


def passes_call(xs):
    for x in items(xs):
        yield x


def passes_twice(xs):
    for x in passes_call(xs):
        yield x


def returns(xs):
    for x in xs:
        yield x
    return "ignored"


def doubled(it):
    for x in it:
        yield x * 2


def lengths(xs):
    for x in xs:
        yield len(x)


def inverses(xs):
    for x in xs:
        yield 10 // x


def walk(node):
    yield node[0]
    for child in node[1]:
        for x in walk(child):
            yield x


def flat(node):
    if isinstance(node, list):
        for child in node:
            for x in flat(child):
                yield x
    else:
        yield node


class Bag:
    def __init__(self, xs):
        self.xs = xs

    def __iter__(self):
        for x in self.xs:
            yield x


class Shelf:
    def __init__(self, bag):
        self.bag = bag

    def __iter__(self):
        for x in iter(self.bag):
            yield x


XS = list(range(40))
WORDS = ["a", "bb", "ccc", "dddd"]


class Items(unittest.TestCase):
    def test_one_level(self):
        for n in SIZES:
            for i in range(n):
                got = []
                for x in passes_call(XS):
                    got.append(x)
                if got != XS:
                    self.assertEqual(got, XS, (n, i))

    def test_two_and_three_levels(self):
        for n in SIZES:
            for i in range(n):
                got = [x for x in passes_twice(WORDS)]
                more = [x for x in passes(passes_twice(WORDS))]
                if got != WORDS or more != WORDS:
                    self.assertEqual((got, more), (WORDS, WORDS), (n, i))

    def test_many_levels(self):
        for depth in (1, 5, 8, 9, 10, 17):
            for i in range(600):
                g = items(WORDS)
                for _ in range(depth):
                    g = passes(g)
                got = []
                for x in g:
                    got.append(x)
                if got != WORDS:
                    self.assertEqual(got, WORDS, (depth, i))

    def test_over_a_counting_generator(self):
        for n in SIZES:
            for i in range(n):
                k = i % 7
                total = 0
                for x in passes(count(k)):
                    total += x
                if total != k * (k - 1) // 2:
                    self.assertEqual(total, k * (k - 1) // 2, (n, i))

    def test_over_other_iterables(self):
        for n in SIZES:
            for i in range(n):
                a = list(passes(iter(XS)))
                b = list(passes(XS))
                c = list(passes(range(5)))
                d = list(passes(map(len, WORDS)))
                e = list(passes(Bag(WORDS)))
                f = list(passes({"k": 1, "m": 2}))
                if (a, b, c, d, e, f) != (
                    XS,
                    XS,
                    [0, 1, 2, 3, 4],
                    [1, 2, 3, 4],
                    WORDS,
                    ["k", "m"],
                ):
                    self.fail((n, i, a, b, c, d, e, f))

    def test_bodies_that_do_more(self):
        for n in SIZES:
            for i in range(n):
                a = [x for x in doubled(items(XS))]
                b = [x for x in passes(doubled(count(5)))]
                c = [x for x in passes(lengths(WORDS))]
                d = [x for x in lengths(passes(WORDS))]
                if (a, b, c, d) != (
                    [x * 2 for x in XS],
                    [0, 2, 4, 6, 8],
                    [1, 2, 3, 4],
                    [1, 2, 3, 4],
                ):
                    self.fail((n, i, a, b, c, d))

    def test_methods(self):
        shelf = Shelf(Bag(WORDS))
        for n in SIZES:
            for i in range(n):
                got = []
                for x in shelf:
                    got.append(x)
                if got != WORDS:
                    self.assertEqual(got, WORDS, (n, i))

    def test_trees(self):
        tree = (1, [(2, [(3, []), (4, [])]), (5, [(6, [(7, [(8, [])])])])])
        nested = [1, [2, [3, [4, [5, [6, [7, [8, [9, [10, [11, [12]]]]]]]]]]]]
        for n in SIZES:
            for i in range(n // 4 + 1):
                a = [x for x in walk(tree)]
                b = [x for x in flat(nested)]
                if a != [1, 2, 3, 4, 5, 6, 7, 8] or b != list(range(1, 13)):
                    self.fail((n, i, a, b))


class Ends(unittest.TestCase):
    def test_return_value_is_dropped(self):
        for n in SIZES:
            for i in range(n):
                g = passes(returns(WORDS))
                got = []
                for x in g:
                    got.append(x)
                again = next(g, "done")
                if got != WORDS or again != "done":
                    self.fail((n, i, got, again))

    def test_stop_iteration_carries_none(self):
        for i in range(3000):
            g = passes(returns(WORDS[:2]))
            next(g)
            next(g)
            with self.assertRaises(StopIteration) as caught:
                next(g)
            self.assertIsNone(caught.exception.value)
            self.assertIsNone(g.gi_frame)

    def test_empty_inner(self):
        for n in SIZES:
            for i in range(n):
                got = [x for x in passes(items(()))]
                more = [x for x in passes(passes(count(0)))]
                if got or more:
                    self.fail((n, i, got, more))

    def test_inner_ends_then_outer_stays_ended(self):
        for i in range(3000):
            inner = items(WORDS)
            g = passes(inner)
            self.assertEqual(list(g), WORDS)
            self.assertEqual(list(g), [])
            self.assertEqual(list(inner), [])


class State(unittest.TestCase):
    def test_loop_name_holds_the_last_item(self):
        for i in range(3000):
            g = passes(items(WORDS))
            for want in WORDS:
                got = next(g)
                self.assertEqual(got, want)
                self.assertEqual(g.gi_frame.f_locals["x"], want)
                self.assertFalse(g.gi_running)

    def test_shared_inner(self):
        for n in SIZES:
            for i in range(n):
                inner = count(6)
                a, b = passes(inner), passes(inner)
                got = [next(a), next(b), next(a), next(inner), next(b), next(a)]
                rest = (next(a, "end"), next(b, "end"), next(inner, "end"))
                if got != [0, 1, 2, 3, 4, 5] or rest != ("end", "end", "end"):
                    self.fail((n, i, got, rest))

    def test_inner_stepped_between_items(self):
        for n in SIZES:
            for i in range(n):
                inner = items(XS)
                got = []
                for x in passes(inner):
                    got.append(x)
                    next(inner, None)
                if got != XS[::2]:
                    self.assertEqual(got, XS[::2], (n, i))

    def test_outer_closed_leaves_inner(self):
        for i in range(3000):
            inner = items(WORDS)
            g = passes(inner)
            self.assertEqual(next(g), "a")
            g.close()
            self.assertEqual(next(g, "closed"), "closed")
            self.assertEqual(next(inner), "bb")

    def test_inner_closed_ends_outer(self):
        for i in range(3000):
            inner = items(WORDS)
            g = passes(inner)
            self.assertEqual(next(g), "a")
            inner.close()
            self.assertEqual(next(g, "ended"), "ended")
            self.assertIsNone(g.gi_frame)

    def test_generator_over_itself(self):
        def via(box):
            for x in box[0]:
                yield x

        for i in range(2000):
            box = []
            g = via(box)
            box.append(g)
            with self.assertRaises(ValueError):
                next(g)
            self.assertEqual(next(g, "over"), "over")
            one, two = [], []
            a, b = via(one), via(two)
            one.append(b)
            two.append(a)
            with self.assertRaises(ValueError):
                next(a)
            self.assertEqual((next(a, "over"), next(b, "over")), ("over", "over"))

    def test_send_and_throw(self):
        for i in range(3000):
            g = passes(items(WORDS))
            self.assertEqual(next(g), "a")
            self.assertEqual(g.send("ignored"), "bb")
            with self.assertRaises(KeyError):
                g.throw(KeyError("k"))
            self.assertEqual(next(g, "over"), "over")


class Errors(unittest.TestCase):
    def test_inner_raises_partway(self):
        for n in SIZES:
            for i in range(n):
                got = []
                g = passes(inverses([1, 2, 5, 0, 10]))
                try:
                    for x in g:
                        got.append(x)
                except ZeroDivisionError as e:
                    names = []
                    tb = e.__traceback__
                    while tb is not None:
                        names.append(tb.tb_frame.f_code.co_name)
                        tb = tb.tb_next
                else:
                    names = None
                if got != [10, 5, 2] or names != [
                    "test_inner_raises_partway",
                    "passes",
                    "inverses",
                ]:
                    self.fail((n, i, got, names))
                if next(g, "over") != "over":
                    self.fail((n, i))

    def test_inner_body_calls(self):
        for n in SIZES:
            for i in range(n):
                g = passes(lengths(["ab", "c", 5, "def"]))
                got = [next(g), next(g)]
                try:
                    next(g)
                except TypeError:
                    got.append("type")
                got.append(next(g, "over"))
                if got != [2, 1, "type", "over"]:
                    self.fail((n, i, got))

    def test_consumer_breaks(self):
        for n in SIZES:
            for i in range(n):
                inner = items(XS)
                for x in passes(inner):
                    if x == 3:
                        break
                if next(inner) != 4:
                    self.fail((n, i))


class Lifetimes(unittest.TestCase):
    def test_replaced_items_die_in_order(self):
        def fresh(k):
            j = 0
            while j < k:
                yield Noted(j)
                j += 1

        for i in range(2500):
            del LOG[:]
            seen = []
            for x in passes(fresh(4)):
                seen.append((x.name, list(LOG)))
                del x
            gc.collect() if i % 500 == 0 else None
            self.assertEqual(
                seen,
                [(0, []), (1, [0]), (2, [0, 1]), (3, [0, 1, 2])],
                i,
            )
            self.assertEqual(LOG, [0, 1, 2, 3], i)

    def test_generators_die_with_the_loop(self):
        for i in range(2500):
            inner = items(WORDS)
            outer = passes(inner)
            refs = weakref.ref(inner), weakref.ref(outer)
            del inner
            for x in outer:
                pass
            del outer
            self.assertEqual((refs[0](), refs[1]()), (None, None), i)

    def test_abandoned_partway(self):
        for i in range(2500):
            inner = items(WORDS)
            outer = passes(inner)
            refs = weakref.ref(inner), weakref.ref(outer)
            del inner
            next(outer)
            next(outer)
            del outer
            self.assertEqual((refs[0](), refs[1]()), (None, None), i)


if __name__ == "__main__":
    unittest.main()
