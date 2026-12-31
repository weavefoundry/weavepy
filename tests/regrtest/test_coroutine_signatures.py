"""Coroutine, generator, and async generator functions of every parameter
shape, called every way in hot loops: awaited, kept, bound, and refused."""

import functools
import gc
import types
import unittest
import unittest.mock

N = 250

SIGNATURES = [
    "",
    "a",
    "a, b=2",
    "a, b=2, c=3",
    "a, /, b=2",
    "a, b=2, /",
    "*args",
    "**kw",
    "*args, **kw",
    "a, *args",
    "a, **kw",
    "a, b=2, *args, **kw",
    "a, *, k",
    "a, *, k=9",
    "a=1, *args, k, j=8, **kw",
    "a, /, **kw",
    "*, k=1",
    "*, k, **kw",
]

CALLS = [
    "f()",
    "f(1)",
    "f(1, 5)",
    "f(1, 5, 6)",
    "f(1, 5, 6, 7)",
    "f(a=1)",
    "f(1, b=5)",
    "f(b=5, a=1)",
    "f(1, k=4)",
    "f(k=4)",
    "f(1, a=2)",
    "f(1, z=2)",
    "f(1, b=5, z=2, k=3)",
    "f(*t)",
    "f(*e)",
    "f(1, *t)",
    "f(**d)",
    "f(*t, **d)",
    "f(*e, **d)",
    "f(*t, k=1)",
    "f(1, **o)",
    "f(*e, **o)",
    "f(*t, **o)",
]

SPACE = {"t": (1, 5), "e": (), "d": {"k": 4}, "o": {"a": 6}}


def names_of(signature):
    names = []
    for part in signature.split(","):
        part = part.strip().lstrip("*").split("=")[0]
        if part and part != "/":
            names.append(part)
    return names


def result(signature):
    return "(" + "".join("%r, %s, " % (n, n) for n in names_of(signature)) + ")"


def build(source):
    space = dict(SPACE)
    exec(source, space)
    return space


def drive(coro):
    try:
        coro.send(None)
    except StopIteration as e:
        return e.value
    raise AssertionError("suspended")


def outcome(f, *args):
    try:
        return "ok", f(*args)
    except TypeError as e:
        return "TypeError", str(e)


def normal(value):
    # A function's messages carry its own name, the same in both.
    return value


PLAIN = "def f(%s):\n    return %s\n"
CORO = "async def f(%s):\n    return %s\n"
GEN = "def f(%s):\n    yield %s\n"
AGEN = "async def f(%s):\n    yield %s\n"


class SignatureTests(unittest.TestCase):
    def check(self, body, use, turns=N):
        for signature in SIGNATURES:
            source = body % (signature, result(signature))
            plain = build(PLAIN % (signature, result(signature)))
            for call in CALLS:
                want = outcome(eval, "[%s]" % call, plain)
                if want[0] == "ok":
                    want = "ok", want[1][0]
                space = build(source + use.replace("CALL", call))
                run = space["run"]
                for turn in range(turns if want[0] == "ok" else 20):
                    got = outcome(run)
                    if got != want:
                        self.fail("(%s) %s turn %d: %r is not %r" % (signature, call, turn, got, want))

    def test_awaited(self):
        self.check(
            CORO,
            "async def outer():\n"
            "    return await CALL\n"
            "def run():\n"
            "    try:\n"
            "        outer().send(None)\n"
            "    except StopIteration as e:\n"
            "        return e.value\n",
        )

    def test_kept(self):
        self.check(
            CORO,
            "async def outer():\n"
            "    c = CALL\n"
            "    return await c\n"
            "def run():\n"
            "    try:\n"
            "        outer().send(None)\n"
            "    except StopIteration as e:\n"
            "        return e.value\n",
        )

    def test_generator(self):
        self.check(GEN, "def run():\n    for x in CALL:\n        return x\n")
        self.check(GEN, "def run():\n    return next(CALL)\n", 60)

    def test_generator_delegated(self):
        self.check(
            GEN,
            "def outer():\n    yield from CALL\ndef run():\n    return list(outer())[0]\n",
            120,
        )

    def test_async_generator(self):
        self.check(
            AGEN,
            "async def outer():\n"
            "    async for x in CALL:\n"
            "        return x\n"
            "def run():\n"
            "    try:\n"
            "        outer().send(None)\n"
            "    except StopIteration as e:\n"
            "        return e.value\n",
            120,
        )


async def leaf(a, *args, k=1, **kw):
    return a, args, k, kw


async def swallow(*args, **kw):
    kw["mine"] = 1
    return args, kw


@types.coroutine
def pause(value):
    got = yield value
    return got


async def parks(a, *args, k=1, **kw):
    got = await pause(a)
    return got, args, k, kw


async def fails(*args, **kw):
    raise KeyError(args, kw)


def deco(f):
    @functools.wraps(f)
    async def wrapper(*args, **kw):
        return await f(*args, **kw)

    return wrapper


class Holder:
    def __init__(self):
        self.tag = "t"

    async def meth(self, a, b=2, *args, k=1, **kw):
        return self.tag, a, b, args, k, kw

    @classmethod
    async def cm(cls, *args, **kw):
        return cls.__name__, args, kw

    @staticmethod
    async def sm(*args, k):
        return args, k

    def gen(self, *args, **kw):
        yield self.tag, args, kw


class CallTests(unittest.TestCase):
    def test_methods(self):
        h = Holder()

        async def go(i):
            t = (i, 5, 6)
            d = {"k": 3, "z": 4}
            return (
                await h.meth(i),
                await h.meth(i, k=2),
                await h.meth(*t, **d),
                await h.cm(i, z=1),
                await h.sm(i, k=2),
                await Holder.meth(h, i, b=3),
                next(h.gen(*t, **d)),
                next(h.gen(z=i)),
            )

        for i in range(N):
            self.assertEqual(
                drive(go(i)),
                (
                    ("t", i, 2, (), 1, {}),
                    ("t", i, 2, (), 2, {}),
                    ("t", i, 5, (6,), 3, {"z": 4}),
                    ("Holder", (i,), {"z": 1}),
                    ((i,), 2),
                    ("t", i, 3, (), 1, {}),
                    ("t", (i, 5, 6), {"k": 3, "z": 4}),
                    ("t", (), {"z": i}),
                ),
            )

    def test_keywords_are_the_callees_own(self):
        shared = {"a": 1}

        async def go():
            first = await swallow(**shared)
            second = await swallow(1, b=2)
            third = await swallow()
            return first, second, third

        for _ in range(N):
            first, second, third = drive(go())
            self.assertEqual(first, ((), {"a": 1, "mine": 1}))
            self.assertEqual(second, ((1,), {"b": 2, "mine": 1}))
            self.assertEqual(third, ((), {"mine": 1}))
        self.assertEqual(shared, {"a": 1})

    def test_suspends(self):
        async def go(i):
            t = (i, 7)
            one = await parks(i, z=1)
            two = await parks(*t, k=2)
            three = await parks(*t, **{"k": 3, "y": 4})
            return one, two, three

        for i in range(N):
            c = go(i)
            self.assertEqual(c.send(None), i)
            self.assertEqual(c.send("a"), i)
            self.assertEqual(c.send("b"), i)
            with self.assertRaises(StopIteration) as cm:
                c.send("c")
            self.assertEqual(
                cm.exception.value,
                (("a", (), 1, {"z": 1}), ("b", (7,), 2, {}), ("c", (7,), 3, {"y": 4})),
            )

    def test_raises(self):
        async def go(i):
            try:
                await fails(i, z=1)
            except KeyError as e:
                first = e.args
            try:
                await fails(*(i, 2), **{"y": 3})
            except KeyError as e:
                return first, e.args, e.__traceback__.tb_next.tb_frame.f_code.co_name

        for i in range(N):
            self.assertEqual(
                drive(go(i)),
                (((i,), {"z": 1}), ((i, 2), {"y": 3}), "fails"),
            )

    def test_wrapped_names(self):
        w = deco(parks)
        self.assertEqual(w.__name__, "parks")

        async def go(i):
            return await w(i, k=5)

        for i in range(N):
            c = go(i)
            self.assertEqual(c.send(None), i)
            inner = c.cr_await
            self.assertEqual(inner.__name__, "parks")
            self.assertEqual(inner.__qualname__, "parks")
            self.assertEqual(inner.cr_code.co_name, "wrapper")
            with self.assertRaises(StopIteration) as cm:
                c.send(1)
            self.assertEqual(cm.exception.value, (1, (), 5, {}))
        # The name in force at the call is what the coroutine keeps.
        w.__name__ = "other"
        w.__qualname__ = "q.other"
        c = go(1)
        c.send(None)
        self.assertEqual(c.cr_await.__name__, "other")
        self.assertEqual(c.cr_await.__qualname__, "q.other")
        w.__name__ = "wrapper"
        self.assertEqual(c.cr_await.__name__, "other")
        c.close()
        c = go(1)
        c.send(None)
        self.assertEqual(c.cr_await.__name__, "wrapper")
        c.close()

    def test_defaults_replaced(self):
        async def f(a, b=1, *, k=2, **kw):
            return a, b, k, kw

        def g(a, b=1, *, k=2, **kw):
            yield a, b, k, kw

        async def go(i):
            t = (i,)
            return await f(i), await f(*t), await f(i, z=1), next(g(i)), next(g(*t, z=1))

        def want(i, b, k):
            return (
                (i, b, k, {}),
                (i, b, k, {}),
                (i, b, k, {"z": 1}),
                (i, b, k, {}),
                (i, b, k, {"z": 1}),
            )

        for i in range(N):
            self.assertEqual(drive(go(i)), want(i, 1, 2))
        f.__defaults__ = g.__defaults__ = (10,)
        for i in range(N):
            self.assertEqual(drive(go(i)), want(i, 10, 2))
        f.__kwdefaults__ = {"k": 20}
        g.__kwdefaults__ = {"k": 20}
        for i in range(N):
            self.assertEqual(drive(go(i)), want(i, 10, 20))
        f.__defaults__ = None
        with self.assertRaisesRegex(TypeError, "missing 1 required positional argument: 'b'"):
            drive(go(1))
        f.__defaults__ = (1,)
        f.__kwdefaults__ = None
        with self.assertRaisesRegex(TypeError, "missing 1 required keyword-only argument: 'k'"):
            drive(go(1))

    def test_cells(self):
        async def f(a, *args, k=1, **kw):
            def inner():
                return a, args, k, kw

            a += 1
            return inner()

        def g(a, *args, **kw):
            def inner():
                return a, args, kw

            yield inner()

        async def go(i):
            t = (i, 5)
            return await f(i, z=2), await f(*t, **{"k": 3}), next(g(*t, z=1))

        for i in range(N):
            self.assertEqual(
                drive(go(i)),
                ((i + 1, (), 1, {"z": 2}), (i + 1, (5,), 3, {}), (i, (5,), {"z": 1})),
            )

    def test_recursion(self):
        async def down(n, *args, **kw):
            if n == 0:
                return len(args), kw
            return await down(n - 1, *args, n, **kw)

        async def forever(*args, **kw):
            return await forever(*args, **kw)

        for _ in range(60):
            self.assertEqual(drive(down(20, z=1)), (20, {"z": 1}))
        async def plain(n):
            return await plain(n + 1)

        import warnings

        # (The one that the limit refuses is over: nobody warns of it.)
        with warnings.catch_warnings(record=True) as seen:
            warnings.simplefilter("always")
            with unittest.mock.patch("sys.unraisablehook", seen.append):
                for _ in range(20):
                    with self.assertRaises(RecursionError):
                        drive(forever(1, z=2))
                    with self.assertRaises(RecursionError):
                        drive(plain(1))
        self.assertEqual(seen, [])
        self.assertEqual(drive(down(3, z=1)), (3, {"z": 1}))

    def test_refused_resume_ends_a_generator(self):
        log = []

        def g():
            try:
                yield 1
                yield 2
            finally:
                log.append("cleaned up")

        def deepest(step, gen, seen):
            try:
                deepest(step, gen, seen)
            except RecursionError:
                if not seen:
                    try:
                        step(gen)
                    except RecursionError:
                        seen.append(gen.gi_frame is None)
                raise

        for started in (False, True):
            for _ in range(10):
                gen = g()
                if started:
                    next(gen)
                seen = []
                with self.assertRaises(RecursionError):
                    deepest(next, gen, seen)
                self.assertEqual(seen, [True])
                self.assertIsNone(gen.gi_frame)
                self.assertEqual(list(gen), [])
        self.assertEqual(log, [])


class Dies:
    log = []

    def __init__(self, tag):
        self.tag = tag

    def __del__(self):
        Dies.log.append(self.tag)


class LifetimeTests(unittest.TestCase):
    def test_arguments_die_with_the_call(self):
        async def go(i):
            log = []
            await leaf(Dies(1), Dies(2), k=Dies(3), z=Dies(4))
            log.append(sorted(Dies.log))
            Dies.log.clear()
            await leaf(*(Dies(5),), **{"y": Dies(6)})
            log.append(sorted(Dies.log))
            Dies.log.clear()
            return log

        for i in range(N):
            Dies.log.clear()
            self.assertEqual(drive(go(i)), [[1, 2, 3, 4], [5, 6]])

    def test_refused_calls_leave_nothing(self):
        async def two(a, b):
            return a

        async def go():
            try:
                await two(Dies(1), z=Dies(2))
            except TypeError:
                pass

        for _ in range(N):
            Dies.log.clear()
            drive(go())
            self.assertEqual(sorted(Dies.log), [1, 2])

    def test_never_awaited(self):
        import warnings

        async def go():
            c = leaf(Dies(1), z=Dies(2))
            del c

        for _ in range(60):
            Dies.log.clear()
            with warnings.catch_warnings(record=True) as seen:
                warnings.simplefilter("always")
                drive(go())
            self.assertEqual(len(seen), 1)
            self.assertIn("coroutine 'leaf' was never awaited", str(seen[0].message))
            # (The warning holds the coroutine.)
            del seen
            gc.collect()
            self.assertEqual(sorted(Dies.log), [1, 2])


if __name__ == "__main__":
    unittest.main()
