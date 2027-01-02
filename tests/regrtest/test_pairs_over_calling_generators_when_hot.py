"""`for i, x in enumerate(gen)` and `for a, b in zip(gen, ...)` where the
generator's body calls something on every item, once the code is hot:
the pairs arrive once and in order with the right count, either source's
end ends the loop and leaves the other where `zip` leaves it, a raise in
the body or in what it calls reaches the loop with every frame in its
traceback, the body sees its consumer as its caller, a shared adapter
goes on where the loop left it, and what the loop's names held dies when
the next pair replaces it."""
import sys
import unittest

SIZES = (2, 300, 3000)
LOG = []


class Noted:
    def __init__(self, name):
        self.name = name

    def __del__(self):
        LOG.append(self.name)


def ident(x):
    return x


def lens(xs):
    for x in xs:
        yield len(x)


def calls(xs):
    for x in xs:
        yield ident(x)


def uppers(xs):
    for x in xs:
        yield x.upper()


def pairs(xs):
    for x in xs:
        yield ident(x), len(x)


def counted(n):
    i = 0
    while i < n:
        yield ident(i)
        i += 1


def fails_at(xs, at):
    for i, x in enumerate(xs):
        if i == at:
            raise KeyError(ident(x))
        yield ident(x)


def boom(x):
    raise ValueError(x)


def fails_in_call(xs, at):
    for i, x in enumerate(xs):
        yield ident(x) if i != at else boom(x)


def stops(xs, at):
    for i, x in enumerate(xs):
        if i == at:
            raise StopIteration(ident(x))
        yield ident(x)


def callers():
    return sys._getframe(1).f_code.co_name, sys._getframe(2).f_code.co_name


def frames(n):
    for _ in range(n):
        yield callers()


def with_finally(xs, log):
    try:
        for x in xs:
            yield ident(x)
    finally:
        log.append("closed")


def words(n):
    return [str(i) * (i % 3 + 1) for i in range(n)]


def enum_sum(xs):
    total = 0
    for i, n in enumerate(lens(xs)):
        total += i * n
    return total


def enum_list(xs, start=0):
    out = []
    for i, x in enumerate(calls(xs), start):
        out.append((i, x))
    return out


def enum_whole(xs):
    out = []
    for t in enumerate(uppers(xs)):
        out.append(t)
    return out


def enum_nested(xs):
    out = []
    for i, (x, n) in enumerate(pairs(xs)):
        out.append((i, x, n))
    return out


def zip_gen_first(xs, ys):
    out = []
    for a, b in zip(calls(xs), ys):
        out.append((a, b))
    return out


def zip_gen_second(xs, ys):
    out = []
    for a, b in zip(xs, calls(ys)):
        out.append((a, b))
    return out


def zip_two_gens(xs, ys):
    out = []
    for a, b in zip(calls(xs), lens(ys)):
        out.append((a, b))
    return out


def zip_three(xs):
    out = []
    for a, b, c in zip(calls(xs), lens(xs), xs):
        out.append((a, b, c))
    return out


def zip_strict(xs, ys):
    out = []
    for a, b in zip(calls(xs), ys, strict=True):
        out.append((a, b))
    return out


def first_where(xs, want):
    for i, x in enumerate(calls(xs)):
        if x == want:
            return i
    return -1


def skipping(xs):
    out = []
    for i, x in enumerate(calls(xs)):
        if i % 3:
            continue
        out.append((i, x))
        if len(out) == 40:
            break
    return out


class Holder:
    def __init__(self, xs):
        self.xs = xs

    def each(self):
        for x in self.xs:
            yield self.shape(x)

    def shape(self, x):
        return x + "!"

    def numbered(self):
        return [(i, x) for i, x in enumerate(self.each())]


class Pairs(unittest.TestCase):
    def test_enumerate(self):
        for n in SIZES:
            xs = words(n)
            want = sum(i * len(x) for i, x in zip(range(n), xs))
            for _ in range(60):
                self.assertEqual(enum_sum(xs), want)

    def test_enumerate_start(self):
        xs = words(40)
        for start in (0, 7, -3, 2**40):
            for _ in range(80):
                self.assertEqual(
                    enum_list(xs, start), [(start + i, x) for i, x in zip(range(40), xs)]
                )

    def test_enumerate_past_the_machine_word(self):
        xs = words(6)
        start = 2**63 - 3
        for _ in range(300):
            self.assertEqual(
                enum_list(xs, start), [(start + i, x) for i, x in zip(range(6), xs)]
            )

    def test_enumerate_whole_pair(self):
        xs = words(30)
        for _ in range(120):
            got = enum_whole(xs)
        self.assertEqual(got, [(i, xs[i].upper()) for i in range(30)])
        self.assertTrue(all(type(t) is tuple for t in got))

    def test_enumerate_nested_unpack(self):
        xs = words(30)
        for _ in range(120):
            got = enum_nested(xs)
        self.assertEqual(got, [(i, xs[i], len(xs[i])) for i in range(30)])

    def test_zip(self):
        for n in SIZES:
            xs, ys = words(n), list(range(n))
            want = [(xs[i], ys[i]) for i in range(n)]
            for _ in range(40):
                self.assertEqual(zip_gen_first(xs, ys), want)
                self.assertEqual(zip_gen_second(ys, xs), [(b, a) for a, b in want])
                self.assertEqual(zip_two_gens(xs, xs), [(x, len(x)) for x in xs])

    def test_zip_three_and_strict(self):
        xs = words(25)
        for _ in range(120):
            self.assertEqual(zip_three(xs), [(x, len(x), x) for x in xs])
            self.assertEqual(zip_strict(xs, xs), [(x, x) for x in xs])
        with self.assertRaises(ValueError):
            zip_strict(xs, xs[:-1])
        with self.assertRaises(ValueError):
            zip_strict(xs[:-1], xs)

    def test_empty(self):
        for _ in range(300):
            self.assertEqual(enum_list([]), [])
            self.assertEqual(zip_gen_first([], [1]), [])
            self.assertEqual(zip_gen_second([1], []), [])
            self.assertEqual(zip_gen_first(["a"], []), [])

    def test_methods_and_comprehensions(self):
        h = Holder(words(20))
        for _ in range(200):
            got = h.numbered()
        self.assertEqual(got, [(i, x + "!") for i, x in enumerate(words(20))])
        for _ in range(200):
            got = [i + n for i, n in enumerate(len(x) for x in h.xs)]
        self.assertEqual(got, [i + len(x) for i, x in enumerate(h.xs)])

    def test_early_exits(self):
        xs = words(200)
        for _ in range(60):
            self.assertEqual(first_where(xs, xs[150]), xs.index(xs[150]))
            self.assertEqual(first_where(xs, "none"), -1)
            self.assertEqual(skipping(xs), [(i, xs[i]) for i in range(0, 120, 3)])


class Ends(unittest.TestCase):
    def test_zip_leaves_the_longer_source(self):
        for _ in range(300):
            g = counted(10)
            got = [(a, b) for a, b in zip(g, "abc")]
            self.assertEqual(got, [(0, "a"), (1, "b"), (2, "c")])
            # (The first source gave one more item, which the zip dropped.)
            self.assertEqual(next(g), 4)
            g = counted(10)
            got = [(a, b) for a, b in zip("abc", g)]
            self.assertEqual(got, [("a", 0), ("b", 1), ("c", 2)])
            self.assertEqual(next(g), 3)

    def test_zip_generator_ends_first(self):
        for _ in range(300):
            it = iter(range(10))
            got = [(a, b) for a, b in zip(counted(3), it)]
            self.assertEqual(got, [(0, 0), (1, 1), (2, 2)])
            self.assertEqual(next(it), 3)
            it = iter(range(10))
            got = [(a, b) for a, b in zip(it, counted(3))]
            self.assertEqual(got, [(0, 0), (1, 1), (2, 2)])
            # (The first source gave an item before the generator ended.)
            self.assertEqual(next(it), 4)

    def test_shared_adapter_goes_on(self):
        for _ in range(300):
            e = enumerate(calls("abcdef"))
            for i, x in e:
                if i == 2:
                    break
            self.assertEqual(next(e), (3, "d"))
            self.assertEqual(list(e), [(4, "e"), (5, "f")])
            self.assertRaises(StopIteration, next, e)
            z = zip(calls("abcdef"), range(6))
            for a, b in z:
                if b == 2:
                    break
            self.assertEqual(next(z), ("d", 3))

    def test_adapter_stepped_between_pairs(self):
        for _ in range(300):
            e = enumerate(calls(range(10)))
            got = []
            for i, x in e:
                got.append((i, x))
                next(e, None)
            self.assertEqual(got, [(0, 0), (2, 2), (4, 4), (6, 6), (8, 8)])

    def test_generator_stepped_between_pairs(self):
        for _ in range(300):
            g = calls(range(10))
            got = []
            for i, x in enumerate(g):
                got.append((i, x))
                next(g, None)
            self.assertEqual(got, [(0, 0), (1, 2), (2, 4), (3, 6), (4, 8)])

    def test_body_steps_its_own_adapter(self):
        def body(box):
            for x in range(4):
                yield ident(x)
            yield next(box[0])

        for _ in range(200):
            box = []
            box.append(enumerate(body(box)))
            got = []
            with self.assertRaises(ValueError):
                for i, x in box[0]:
                    got.append((i, x))
            self.assertEqual(got, [(0, 0), (1, 1), (2, 2), (3, 3)])

    def test_finally_runs_at_break(self):
        for _ in range(300):
            log = []
            for i, x in enumerate(with_finally("abcdef", log)):
                if i == 1:
                    break
            del i, x
            self.assertEqual(log, ["closed"])
            log = []
            for i, x in enumerate(with_finally("ab", log)):
                pass
            self.assertEqual(log, ["closed"])


class Errors(unittest.TestCase):
    def names(self, tb):
        out = []
        while tb is not None:
            out.append(tb.tb_frame.f_code.co_name)
            tb = tb.tb_next
        return out

    def consume(self, it, got):
        for i, x in it:
            got.append((i, x))

    def test_body_raises(self):
        for _ in range(300):
            got = []
            e = enumerate(fails_at("abcdef", 3))
            try:
                self.consume(e, got)
            except KeyError as exc:
                self.assertEqual(exc.args, ("d",))
                names = self.names(exc.__traceback__)
            else:
                self.fail("no KeyError")
            self.assertEqual(got, [(0, "a"), (1, "b"), (2, "c")])
            self.assertEqual(names[-2:], ["consume", "fails_at"])
            self.assertRaises(StopIteration, next, e)

    def test_callee_raises(self):
        for _ in range(300):
            got = []
            try:
                self.consume(zip(fails_in_call("abcdef", 2), range(9)), got)
            except ValueError as exc:
                names = self.names(exc.__traceback__)
            else:
                self.fail("no ValueError")
            self.assertEqual(got, [("a", 0), ("b", 1)])
            self.assertEqual(names[-3:], ["consume", "fails_in_call", "boom"])

    def test_second_source_raises(self):
        for _ in range(300):
            got = []
            g = counted(10)
            with self.assertRaises(ValueError):
                self.consume(zip(g, fails_in_call("abcdef", 2)), got)
            self.assertEqual(got, [(0, "a"), (1, "b")])
            # (The first source's third item went with the raise.)
            self.assertEqual(next(g), 3)

    def test_stop_iteration_in_body(self):
        for _ in range(300):
            got = []
            with self.assertRaises(RuntimeError) as cm:
                self.consume(enumerate(stops("abcdef", 2)), got)
            self.assertEqual(got, [(0, "a"), (1, "b")])
            self.assertIsInstance(cm.exception.__cause__, StopIteration)

    def test_body_sees_its_consumer(self):
        def consumer(n):
            return [who for _, who in enumerate(frames(n))]

        def zipped(n):
            return [who for who, _ in zip(frames(n), range(n))]

        for _ in range(100):
            self.assertEqual(consumer(5), [("frames", "consumer")] * 5)
            self.assertEqual(zipped(5), [("frames", "zipped")] * 5)


class Lifetimes(unittest.TestCase):
    def noted(self, n):
        for i in range(n):
            yield Noted(ident(i))

    def test_items_die_as_they_are_replaced(self):
        for _ in range(200):
            del LOG[:]
            seen = []
            for i, x in enumerate(self.noted(4)):
                seen.append((i, list(LOG)))
            del x
            self.assertEqual(seen, [(0, []), (1, [0]), (2, [0, 1]), (3, [0, 1, 2])])
            self.assertEqual(LOG, [0, 1, 2, 3])

    def test_zip_drops_the_unpaired_item(self):
        for _ in range(200):
            del LOG[:]
            for a, b in zip(self.noted(5), "ab"):
                pass
            self.assertEqual(LOG[:1], [0])
            del a
            self.assertEqual(sorted(LOG), [0, 1, 2])


if __name__ == "__main__":
    unittest.main()
