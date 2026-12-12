"""Generators whose bodies call builtins on every item (`yield len(x)`,
`yield x.strip()`, `yield int(s)`), once the code is hot: every consumer
gets the same items in order, a call that raises reaches the consumer as
the generator's own raise (its frame and line in the traceback, the
context of whatever the consumer was handling, `StopIteration` turned
into `RuntimeError`), a handler in the body catches it and the body goes
on, the generator is finished after an escape, operands die where the
call ends, a warning names the body's line, and a body whose callee is a
Python function keeps working beside one whose callee is a builtin."""
import datetime
import itertools
import sys
import traceback
import unittest
import warnings

SIZES = (2, 300, 3000)
WORDS = ["a", "bb", "ccc", "dddd", " ee ", "F", "", "hh"]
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


def strips(xs):
    for x in xs:
        yield x.strip()


def uppers(xs):
    for x in xs:
        yield x.upper()


def ints(xs):
    for x in xs:
        yield int(x)


def mixed(xs):
    for x in xs:
        if x.startswith("d") or isinstance(x, bytes):
            continue
        yield x.upper(), len(x), str(len(x)), abs(-len(x))


def lookups(d, keys):
    for k in keys:
        yield d.get(k, -1)


def gathered(xs):
    seen = []
    for x in xs:
        seen.append(len(x))
        yield tuple(seen[-2:])


def pythons(xs):
    for x in xs:
        yield ident(len(x))


def both(xs, flip):
    f = len if flip else ident
    for x in xs:
        yield f(x)


def guarded(xs):
    for x in xs:
        try:
            yield int(x)
        except ValueError:
            yield -1


def finalized(xs, log):
    try:
        for x in xs:
            yield int(x)
    finally:
        log.append("closed")


def nexts(it):
    while True:
        yield next(it)


def held(n):
    for i in range(n):
        yield len([Noted(i)])
        LOG.append(("after", i))


def stamped(n):
    for _ in range(n):
        yield datetime.datetime.utcnow().year


def relay(xs):
    yield from lens(xs)


class Sized:
    def __init__(self, n):
        self.n = n

    def __len__(self):
        if self.n < 0:
            raise LookupError(self.n)
        return self.n


class Peek:
    def __len__(self):
        return len(sys._getframe(1).f_code.co_name)


class Key:
    def __init__(self, k):
        self.k = k

    def __hash__(self):
        return hash(self.k)

    def __eq__(self, other):
        return isinstance(other, Key) and self.k == other.k


def echo(xs):
    got = None
    for x in xs:
        got = yield len(x), got


def words(n):
    return [WORDS[i % len(WORDS)] for i in range(n)]


def digits(n, bad=None):
    return ["x" if i == bad else str(i) for i in range(n)]


class Values(unittest.TestCase):
    def test_for_loops(self):
        for n in SIZES:
            ws = words(n)
            got = []
            for v in lens(ws):
                got.append(v)
            self.assertEqual(got, [len(w) for w in ws])
            got = []
            for v in strips(ws):
                got.append(v)
            self.assertEqual(got, [w.strip() for w in ws])
            got = []
            for v in uppers(ws):
                got.append(v)
            self.assertEqual(got, [w.upper() for w in ws])
            got = []
            for v in ints(digits(n)):
                got.append(v)
            self.assertEqual(got, list(range(n)))

    def test_several_calls_an_item(self):
        for n in SIZES:
            ws = words(n)
            want = [
                (w.upper(), len(w), str(len(w)), len(w))
                for w in ws
                if not w.startswith("d")
            ]
            self.assertEqual(list(mixed(ws)), want)
            got = []
            for row in mixed(ws):
                got.append(row)
            self.assertEqual(got, want)

    def test_dict_and_list_methods(self):
        d = {w: i for i, w in enumerate(WORDS)}
        for n in SIZES:
            keys = words(n) + ["zz", 5, None]
            got = []
            for v in lookups(d, keys):
                got.append(v)
            self.assertEqual(got, [d.get(k, -1) for k in keys])
            ws = words(n)
            ls = [len(w) for w in ws]
            want = [tuple(ls[max(0, i - 1) : i + 1]) for i in range(n)]
            got = []
            for v in gathered(ws):
                got.append(v)
            self.assertEqual(got, want)

    def test_sinks(self):
        for n in SIZES:
            ws = words(n)
            ls = [len(w) for w in ws]
            self.assertEqual(list(lens(ws)), ls)
            self.assertEqual(tuple(lens(ws)), tuple(ls))
            self.assertEqual(sum(lens(ws)), sum(ls))
            self.assertEqual(sorted(lens(ws)), sorted(ls))
            self.assertEqual(max(lens(ws)), max(ls))
            self.assertEqual(set(lens(ws)), set(ls))
            self.assertEqual("".join(uppers(ws)), "".join(w.upper() for w in ws))
            self.assertEqual(4 in lens(ws), 4 in ls)
            self.assertEqual(99 in lens(ws), False)
            self.assertEqual([v + 1 for v in lens(ws)], [v + 1 for v in ls])

    def test_adapters(self):
        for n in SIZES:
            ws = words(n)
            ls = [len(w) for w in ws]
            got = []
            for i, v in enumerate(lens(ws)):
                got.append((i, v))
            self.assertEqual(got, list(enumerate(ls)))
            got = []
            for a, b in zip(lens(ws), ws):
                got.append((a, b))
            self.assertEqual(got, list(zip(ls, ws)))
            got = []
            for v in itertools.islice(lens(ws), 1, n - 1):
                got.append(v)
            self.assertEqual(got, ls[1 : n - 1])
            got = []
            for v in itertools.chain(lens(ws), strips(ws)):
                got.append(v)
            self.assertEqual(got, ls + [w.strip() for w in ws])
            got = []
            for v in filter(None, lens(ws)):
                got.append(v)
            self.assertEqual(got, [v for v in ls if v])
            got = []
            for v in map(str, lens(ws)):
                got.append(v)
            self.assertEqual(got, [str(v) for v in ls])
            got = []
            for v in itertools.accumulate(lens(ws)):
                got.append(v)
            self.assertEqual(got, list(itertools.accumulate(ls)))
            got = []
            for v in relay(ws):
                got.append(v)
            self.assertEqual(got, ls)

    def test_next_and_unpacking(self):
        for _ in range(SIZES[-1]):
            g = lens(WORDS)
            self.assertEqual(next(g), 1)
            self.assertEqual(next(g, None), 2)
            a, b, *rest = g
            self.assertEqual((a, b, rest), (3, 4, [4, 1, 0, 2]))
            self.assertIsNone(next(g, None))

    def test_python_callees_beside_builtins(self):
        for n in SIZES:
            ws = words(n)
            ls = [len(w) for w in ws]
            got = []
            for v in pythons(ws):
                got.append(v)
            self.assertEqual(got, ls)
            self.assertEqual(list(pythons(ws)), ls)
            got = []
            for i, v in enumerate(pythons(ws)):
                got.append((i, v))
            self.assertEqual(got, list(enumerate(ls)))
            for flip in (True, False, True, False):
                got = []
                for v in both(ws, flip):
                    got.append(v)
                self.assertEqual(got, ls if flip else ws)


class PythonHooks(unittest.TestCase):
    def test_len_hooks_among_builtin_items(self):
        for n in SIZES:
            for at in (0, n // 2, n - 1):
                ws = words(n)
                ws[at] = Sized(41)
                want = [41 if i == at else len(w) for i, w in enumerate(words(n))]
                got = []
                for v in lens(ws):
                    got.append(v)
                self.assertEqual(got, want)
                self.assertEqual(list(lens(ws)), want)
            every = [Sized(i) for i in range(n)]
            got = []
            for v in lens(every):
                got.append(v)
            self.assertEqual(got, list(range(n)))

    def test_hook_sees_the_body_as_its_caller(self):
        for n in SIZES:
            ws = words(n)
            ws[n - 1] = Peek()
            got = []
            for v in lens(ws):
                got.append(v)
            self.assertEqual(got[-1], len("lens"))
            self.assertEqual(list(lens([Peek()] * n)), [4] * n)

    def test_raising_hook(self):
        for n in SIZES:
            ws = words(n)
            ws[n - 1] = Sized(-3)
            got = []
            try:
                for v in lens(ws):
                    got.append(v)
            except LookupError as e:
                names = [f.name for f in traceback.extract_tb(e.__traceback__)]
                self.assertEqual(names[-2:], ["lens", "__len__"])
                self.assertEqual(e.args, (-3,))
            else:
                self.fail(n)
            self.assertEqual(got, [len(w) for w in words(n)[: n - 1]])

    def test_hashing_keys(self):
        for n in SIZES:
            d = {Key(i): i for i in range(8)}
            d.update({w: -2 for w in WORDS})
            keys = [Key(i % 11) if i % 3 == 0 else WORDS[i % 8] for i in range(n)]
            want = [d.get(k, -1) for k in keys]
            got = []
            for v in lookups(d, keys):
                got.append(v)
            self.assertEqual(got, want)


class Protocol(unittest.TestCase):
    def test_send_and_throw(self):
        for n in SIZES:
            g = echo(words(n))
            self.assertEqual(g.send(None), (1, None))
            for i in range(1, n):
                self.assertEqual(g.send(i), (len(WORDS[i % 8]), i))
            with self.assertRaises(StopIteration):
                g.send("end")
        for _ in range(SIZES[-1]):
            g = guarded(["1", "x", "3", "4"])
            self.assertEqual(next(g), 1)
            self.assertEqual(g.throw(ValueError), -1)
            self.assertEqual(next(g), -1)
            self.assertEqual(next(g), 3)
            with self.assertRaises(KeyError):
                g.throw(KeyError)
            self.assertIsNone(next(g, None))

    def test_close_midway(self):
        for n in SIZES:
            log = []
            g = finalized(digits(n), log)
            for v in g:
                if v == n // 2:
                    break
            g.close()
            self.assertEqual(log, ["closed"])
            self.assertIsNone(next(g, None))


class Raises(unittest.TestCase):
    def consume(self, how, gen):
        if how == "for":
            out = []
            for v in gen:
                out.append(v)
            return out
        if how == "list":
            return list(gen)
        if how == "next":
            out = []
            while True:
                try:
                    out.append(next(gen))
                except StopIteration:
                    return out
        if how == "enumerate":
            out = []
            for _, v in enumerate(gen):
                out.append(v)
            return out
        if how == "zip":
            out = []
            for v, _ in zip(gen, itertools.repeat(None)):
                out.append(v)
            return out
        if how == "islice":
            out = []
            for v in itertools.islice(gen, 10**9):
                out.append(v)
            return out
        if how == "sum":
            return sum(gen)
        if how == "chain":
            out = []
            for v in itertools.chain(gen, ()):
                out.append(v)
            return out
        raise AssertionError(how)

    HOWS = ("for", "list", "next", "enumerate", "zip", "islice", "sum", "chain")

    def test_escape_reaches_every_consumer(self):
        for how in self.HOWS:
            for n in SIZES:
                # Warm, then a bad item late and early.
                self.consume(how, ints(digits(n)))
                for bad in (n - 1, 0, n // 2):
                    gen = ints(digits(n, bad))
                    try:
                        self.consume(how, gen)
                    except ValueError as e:
                        names = [f.name for f in traceback.extract_tb(e.__traceback__)]
                        lines = [f.line for f in traceback.extract_tb(e.__traceback__)]
                    else:
                        self.fail((how, n, bad))
                    self.assertEqual(names[-1], "ints", (how, n, bad))
                    self.assertEqual(lines[-1], "yield int(x)", (how, n, bad))
                    self.assertIn("consume", names)
                    # Finished: nothing more, no frame.
                    self.assertIsNone(next(gen, None))
                    self.assertIsNone(gen.gi_frame)
                    self.assertFalse(gen.gi_running)

    def test_messages_and_types(self):
        def run(gen):
            try:
                for _ in gen:
                    pass
            except Exception as e:
                return type(e), str(e)
            return None

        for n in SIZES:
            ws = words(n)
            self.assertEqual(run(lens(ws + [5])), (TypeError, "object of type 'int' has no len()"))
            self.assertEqual(run(lens(ws)), None)
            self.assertEqual(
                run(ints(digits(n) + ["4x"])),
                (ValueError, "invalid literal for int() with base 10: '4x'"),
            )
            d = {w: 1 for w in WORDS}
            got = run(lookups(d, ws + [[]]))
            self.assertEqual(got[0], TypeError)
            self.assertIn("unhashable", got[1])
            got = run(uppers(ws + [7]))
            self.assertEqual(got[0], AttributeError)

    def test_context_is_what_the_consumer_handles(self):
        for n in SIZES:
            try:
                try:
                    raise KeyError("outer")
                except KeyError:
                    for _ in ints(digits(n, n - 1)):
                        pass
            except ValueError as e:
                self.assertIsInstance(e.__context__, KeyError)
                self.assertIsNone(e.__cause__)
            else:
                self.fail(n)
            try:
                for _ in ints(digits(n, n - 1)):
                    pass
            except ValueError as e:
                self.assertIsNone(e.__context__)

    def test_handler_in_the_body(self):
        for n in SIZES:
            for bad in (0, n // 2, n - 1):
                want = [-1 if i == bad else i for i in range(n)]
                got = []
                for v in guarded(digits(n, bad)):
                    got.append(v)
                self.assertEqual(got, want)
                self.assertEqual(list(guarded(digits(n, bad))), want)
                got = []
                for i, v in enumerate(guarded(digits(n, bad))):
                    got.append(v)
                self.assertEqual(got, want)
            every = ["x"] * n
            self.assertEqual(list(guarded(every)), [-1] * n)

    def test_finally_runs_once(self):
        for n in SIZES:
            log = []
            with self.assertRaises(ValueError):
                for _ in finalized(digits(n, n - 1), log):
                    pass
            self.assertEqual(log, ["closed"])
            log = []
            for _ in finalized(digits(n), log):
                pass
            self.assertEqual(log, ["closed"])

    def test_stop_iteration_becomes_runtime_error(self):
        for n in SIZES:
            got = []
            try:
                for v in nexts(iter(range(n))):
                    got.append(v)
            except RuntimeError as e:
                self.assertIsInstance(e.__cause__, StopIteration)
                self.assertEqual(str(e), "generator raised StopIteration")
            else:
                self.fail(n)
            self.assertEqual(got, list(range(n)))

    def test_generator_goes_on_after_a_caught_raise(self):
        for n in SIZES:
            g = guarded(["1", "x", "3"] * n)
            got = []
            while True:
                try:
                    got.append(next(g))
                except StopIteration:
                    break
            self.assertEqual(got, [1, -1, 3] * n)


class Lifetimes(unittest.TestCase):
    def test_operands_die_at_the_call(self):
        for n in (2, 300, 1500):
            del LOG[:]
            got = []
            for v in held(n):
                got.append(v)
                LOG.append(("seen", len(got) - 1))
            self.assertEqual(got, [1] * n)
            want = []
            for i in range(n):
                want += [i, ("seen", i), ("after", i)]
            self.assertEqual(LOG, want)
            del LOG[:]
            self.assertEqual(list(held(n)), [1] * n)
            want = []
            for i in range(n):
                want += [i, ("after", i)]
            self.assertEqual(LOG, want)
        del LOG[:]


class Looks(unittest.TestCase):
    def test_warning_names_the_body(self):
        line = stamped.__code__.co_firstlineno + 2
        year = datetime.datetime.now(datetime.timezone.utc).year
        for n in SIZES:
            with warnings.catch_warnings(record=True) as seen:
                warnings.simplefilter("always")
                got = []
                for v in stamped(n):
                    got.append(v)
            self.assertTrue(all(abs(v - year) <= 1 for v in got))
            self.assertEqual(len(seen), n)
            for w in (seen[0], seen[-1]):
                self.assertIs(w.category, DeprecationWarning)
                self.assertEqual(w.lineno, line)
                self.assertEqual(w.filename, __file__)

    def test_state_while_suspended(self):
        for _ in range(SIZES[-1]):
            g = lens(WORDS)
            next(g)
            self.assertFalse(g.gi_running)
            self.assertEqual(g.gi_frame.f_locals["x"], "a")
            self.assertEqual(g.gi_frame.f_lineno, lens.__code__.co_firstlineno + 2)
            self.assertEqual(next(g), 2)
            self.assertEqual(g.gi_frame.f_locals["x"], "bb")
            g.close()
            self.assertIsNone(g.gi_frame)


if __name__ == "__main__":
    unittest.main()
