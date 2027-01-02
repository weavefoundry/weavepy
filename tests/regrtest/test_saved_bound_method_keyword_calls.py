"""Keyword calls of bound methods kept in a name.

`f = obj.method` and then `f(x, key=v)` calls the method's function with
its receiver, whatever else still holds the method object. Each case runs
hot and must agree with CPython: positional and keyword mixes, defaults,
keyword-only parameters, `**kwargs`, errors, a method dropped by its own
call, class and static methods, and methods of builtins.
"""

import unittest

N = 400


class Acc:
    def __init__(self, base):
        self.base = base

    def add(self, x, scale=1, *, shift=0):
        return self.base + x * scale + shift

    def gather(self, *args, **kwargs):
        return (self.base, args, tuple(sorted(kwargs.items())))

    def loop(self, n, step=1):
        total = self.base
        for i in range(n):
            total += step
        return total

    @classmethod
    def make(cls, base=0, *, twice=False):
        return cls(base * 2 if twice else base)

    @staticmethod
    def plain(x, y=1):
        return x - y


class Check:
    def __init__(self):
        self.funcs = {int: self.equal_ints}

    def pick(self, a, b):
        if type(a) == type(b):
            f = self.funcs.get(type(a))
            if f is not None:
                return f
        return self.base_equal

    def base_equal(self, a, b, msg=None):
        if not a == b:
            raise AssertionError(msg or "%r != %r" % (a, b))
        return "base"

    def equal_ints(self, a, b, msg=None):
        if a != b:
            raise AssertionError(msg or "ints differ")
        return "ints"

    def equal(self, a, b, msg=None):
        f = self.pick(a, b)
        return f(a, b, msg=msg)


class SavedBoundMethodKeywordCallTests(unittest.TestCase):
    def test_keyword_mixes(self):
        def run():
            acc = Acc(10)
            f = acc.add
            out = set()
            for i in range(N):
                out.add((f(1, scale=2), f(1, shift=5), f(x=3), f(2, 3, shift=1)))
            return out

        self.assertEqual(run(), {(12, 16, 13, 17)})

    def test_var_keywords(self):
        def run():
            g = Acc(1).gather
            out = set()
            for i in range(N):
                out.add(g(1, 2, a=3, b=4))
                out.add(g(k=i % 2))
            return sorted(out)

        self.assertEqual(
            run(),
            [
                (1, (), (("k", 0),)),
                (1, (), (("k", 1),)),
                (1, (1, 2), (("a", 3), ("b", 4))),
            ],
        )

    def test_method_with_a_loop(self):
        def run():
            f = Acc(5).loop
            total = 0
            for i in range(N):
                total += f(3, step=2)
            return total

        self.assertEqual(run(), 11 * N)

    def test_errors(self):
        def run():
            f = Acc(0).add
            seen = set()
            for i in range(N):
                try:
                    f(1, nope=2)
                except TypeError as e:
                    seen.add("unexpected" in str(e))
                try:
                    f(1, x=2)
                except TypeError as e:
                    seen.add("multiple" in str(e))
                try:
                    f(scale=2)
                except TypeError as e:
                    seen.add("missing" in str(e))
            return seen

        self.assertEqual(run(), {True})

    def test_equality_dispatch(self):
        def run():
            c = Check()
            out = set()
            for i in range(N):
                out.add(c.equal(i, i))
                out.add(c.equal("a", "a", msg="strings"))
                out.add(c.equal(1.5, 1.5))
                try:
                    c.equal(i, i + 1, msg="off by one")
                except AssertionError as e:
                    out.add(str(e))
                try:
                    c.equal([i], [i, i])
                except AssertionError as e:
                    out.add("!=" in str(e))
            return out

        self.assertEqual(run(), {"ints", "base", "off by one", True})

    def test_method_dropped_by_its_call(self):
        log = []

        class Res:
            def __init__(self, name):
                self.name = name

            def __del__(self):
                log.append(self.name)

            def step(self, x, k=0):
                global saved
                saved = None
                return x + k

        def run():
            global saved
            total = 0
            for i in range(N):
                saved = Res(i).step
                total += saved(i, k=1)
                log.append("after")
            return total

        self.assertEqual(run(), sum(range(N)) + N)
        self.assertEqual(log[:4], [0, "after", 1, "after"])
        self.assertEqual(len(log), 2 * N)

    def test_class_and_static_methods(self):
        def run():
            mk = Acc.make
            pl = Acc.plain
            inst_mk = Acc(0).make
            out = set()
            for i in range(N):
                out.add((mk(3, twice=True).base, mk(base=4).base, pl(5, y=2)))
                out.add(inst_mk(1, twice=i % 2 == 0).base)
            return out

        self.assertEqual(run(), {(6, 4, 3), 1, 2})

    def test_builtin_methods(self):
        def run():
            words = []
            add = words.append
            split = "a b  c".split
            enc = "caf\xe9".encode
            fmt = "{a}-{b}".format
            out = set()
            for i in range(N):
                out.add(tuple(split(maxsplit=1)))
                out.add(enc(encoding="latin-1"))
                out.add(fmt(a=1, b=i % 2))
                add(i)
            return out, len(words)

        self.assertEqual(
            run(), ({("a", "b  c"), b"caf\xe9", "1-0", "1-1"}, N)
        )

    def test_same_site_other_callables(self):
        class Other:
            def add(self, x, scale=1, *, shift=0):
                return ("other", x, scale, shift)

        def plain(x, scale=1, *, shift=0):
            return ("plain", x, scale, shift)

        def run():
            fs = [Acc(1).add, Other().add, plain, lambda x, scale=0, shift=0: scale]
            out = set()
            for i in range(N):
                f = fs[i % 4]
                out.add(f(2, scale=3))
            return out

        self.assertEqual(
            run(), {7, ("other", 2, 3, 0), ("plain", 2, 3, 0), 3}
        )


saved = None

if __name__ == "__main__":
    unittest.main()
