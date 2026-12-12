"""`sep.join(gen)` of a generator, as compiled code runs it in a loop.

A fresh generator with a simple body is drained in place and its yields
joined. Everything else must behave as the ordinary join: items that
aren't strings, a generator that raises or stops partway, a generator
another owner already started, `str` subclasses, and bodies that call.
"""

import unittest


class S(str):
    pass


def pairs(s):
    yield s
    yield s


def numbered(n):
    for i in range(n):
        yield "x%d" % i


def mixed(n):
    for i in range(n):
        yield "a"
        yield i


def raising(n):
    for i in range(n):
        yield "a"
    raise ValueError("stop %d" % n)


def calling(n):
    for i in range(n):
        yield str(i).upper()


def subclassed():
    yield S("p")
    yield "q"


def empty():
    return
    yield


class JoinGeneratorTests(unittest.TestCase):
    def loop(self, f, n=600):
        return [f(i) for i in range(n)]

    def test_joins(self):
        self.assertEqual(set(self.loop(lambda i: "".join(pairs("ab")))), {"abab"})
        self.assertEqual(set(self.loop(lambda i: "-".join(numbered(3)))), {"x0-x1-x2"})
        join = ", ".join
        self.assertEqual(set(self.loop(lambda i: join(numbered(2)))), {"x0, x1"})

    def test_genexpr(self):
        words = ["a", "bb", "ccc"]
        out = self.loop(lambda i: "/".join(w * 2 for w in words))
        self.assertEqual(set(out), {"aa/bbbb/cccccc"})

    def test_empty(self):
        self.assertEqual(set(self.loop(lambda i: "+".join(empty()))), {""})

    def test_non_str_item(self):
        def f(i):
            try:
                return ",".join(mixed(2))
            except TypeError as e:
                return str(e)

        self.assertEqual(set(self.loop(f)), {"sequence item 1: expected str instance, int found"})

    def test_raising_generator(self):
        def f(i):
            try:
                return "".join(raising(3))
            except ValueError as e:
                return str(e)

        self.assertEqual(set(self.loop(f)), {"stop 3"})

    def test_started_generator(self):
        def f(i):
            g = numbered(4)
            next(g)
            return "".join(g)

        self.assertEqual(set(self.loop(f)), {"x1x2x3"})

    def test_calling_body(self):
        self.assertEqual(set(self.loop(lambda i: "".join(calling(3)))), {"012"})

    def test_subclass_items(self):
        out = self.loop(lambda i: "".join(subclassed()))
        self.assertEqual(set(out), {"pq"})
        self.assertIs(type(out[-1]), str)

    def test_generator_consumed(self):
        def f(i):
            g = numbered(3)
            s = "".join(g)
            return s, tuple(g)

        self.assertEqual(set(self.loop(f)), {("x0x1x2", ())})

    def test_side_effect_order(self):
        log = []

        def gen():
            log.append("start")
            yield "a"
            log.append("mid")
            yield "b"
            log.append("end")

        def f(i):
            log.clear()
            s = "".join(gen())
            log.append(s)
            return tuple(log)

        self.assertEqual(set(self.loop(f)), {("start", "mid", "end", "ab")})


if __name__ == "__main__":
    unittest.main()
