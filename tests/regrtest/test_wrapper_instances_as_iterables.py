"""Instances that only wrap a sequence, handed to callees that iterate.

A class whose ``__iter__`` is ``return iter(self.items)`` is iterated by
``sum``, ``sorted``, ``join``, ``extend``, the container constructors,
``enumerate``, ``zip``, star unpacking and tuple assignment as the wrapped
sequence itself would be. These tests pin what must not change when a
runtime takes that shortcut: one ``__iter__`` call per consumer, the
length hint's ``__len__`` calls, live iteration under mutation, shared
iterators, replaced methods, finalizers, tracing, and error messages.
They also cover loops over ``enumerate`` and ``zip`` of generators that
finish, return values, raise, or run ``finally`` blocks at their end.
"""

import sys
import unittest

N = 400


class D:
    def __init__(self, items):
        self.items = items

    def __iter__(self):
        return iter(self.items)


class DL(D):
    def __len__(self):
        return len(self.items)


class Counting:
    calls = 0
    lens = 0

    def __init__(self, items):
        self.items = items

    def __iter__(self):
        Counting.calls += 1
        return iter(self.items)

    def __len__(self):
        Counting.lens += 1
        return len(self.items)


class Consumers(unittest.TestCase):
    def check(self, make):
        xs = make([3, 1, 4, 1, 5])
        ss = make(["a", "b", "c"])
        for cls in (D, DL):
            d, q = cls(xs), cls(ss)
            raw = list(xs)
            for i in range(N):
                self.assertEqual(sum(d), 14)
                self.assertEqual(sum(d, i), 14 + i)
                self.assertIs(any(d), True)
                self.assertIs(all(d), True)
                self.assertEqual(min(d), 1)
                self.assertEqual(max(d), 5)
                self.assertEqual(sorted(d), [1, 1, 3, 4, 5])
                self.assertEqual("-".join(q), "a-b-c")
                self.assertEqual(list(d), raw)
                self.assertEqual(tuple(d), tuple(raw))
                self.assertEqual(set(d), {1, 3, 4, 5})
                self.assertEqual(frozenset(d), frozenset(raw))
                self.assertEqual([*d], raw)
                self.assertEqual([0, *d, 9], [0] + raw + [9])
                self.assertEqual((*d,), tuple(raw))
                out = [i]
                out.extend(d)
                self.assertEqual(out, [i] + raw)
                s = {i}
                s.update(d)
                self.assertEqual(s, {i, 1, 3, 4, 5})
                self.assertEqual({1, 9}.union(d), {1, 3, 4, 5, 9})
                self.assertEqual({1, 9}.intersection(d), {1})
                self.assertEqual({1, 9}.difference(d), {9})
                self.assertIs({1, 3}.issubset(d), True)
                self.assertIs({1, 9}.isdisjoint(d), False)
                self.assertEqual(list(enumerate(d)), list(enumerate(raw)))
                self.assertEqual(list(enumerate(d, i)), list(enumerate(raw, i)))
                self.assertEqual(list(zip(d, q)), list(zip(raw, "abc")))
                self.assertEqual(list(zip(q, d, d)), list(zip("abc", raw, raw)))
                self.assertEqual(list(map(abs, d)), raw)
                self.assertEqual(list(map(pow, d, d)), [27, 1, 256, 1, 3125])
                self.assertEqual(list(filter(None, d)), raw)
                self.assertEqual(list(filter(lambda v: v > 2, d)), [3, 4, 5])

    def test_keyword_calls(self):
        for make in (list, tuple):
            d = DL(make([3, 1, 4, 1, 5]))
            raw = [3, 1, 4, 1, 5]
            for i in range(N):
                self.assertEqual(sorted(d, key=lambda v: -v), [5, 4, 3, 1, 1])
                self.assertEqual(sorted(d, reverse=True), [5, 4, 3, 1, 1])
                self.assertEqual(max(d, key=lambda v: -v), 1)
                self.assertEqual(min(d, key=lambda v: -v), 5)
                self.assertEqual(max(d, default=0), 5)
                self.assertEqual(max(D(make([])), default=i), i)
                self.assertEqual(sum(d, start=i), 14 + i)
                self.assertEqual(list(enumerate(d, start=2)), list(enumerate(raw, 2)))
                self.assertEqual(list(zip(d, d, strict=True)), list(zip(raw, raw)))
                with self.assertRaises(ValueError):
                    list(zip(d, D([1]), strict=True))
                self.assertEqual(min(d, 0, key=lambda v: 0 if v is d else 1), d)

    def test_over_a_list(self):
        self.check(list)

    def test_over_a_tuple(self):
        self.check(tuple)

    def test_loops_over_adapters(self):
        d, e = D([1, 2, 3]), D(("x", "y", "z"))
        total = 0
        for i in range(N):
            for j, v in enumerate(d):
                total += j * v
            for a, b in zip(d, e):
                total += a + len(b)
            for a, b in zip(e, d):
                total += b
        self.assertEqual(total, N * (8 + 9 + 6))

    def test_empty_and_other_sources(self):
        cases = [
            (D([]), []),
            (D(()), []),
            (D(range(4)), [0, 1, 2, 3]),
            (D("abc"), ["a", "b", "c"]),
            (D({"k": 1, "j": 2}), ["k", "j"]),
            (D({7}), [7]),
            (D(b"\x01\x02"), [1, 2]),
        ]
        for i in range(N):
            for d, want in cases:
                self.assertEqual(list(d), want)
                self.assertEqual([*d], want)
                self.assertEqual(sorted(d), sorted(want))
                self.assertEqual(len(set(d)), len(want))
                self.assertEqual(list(enumerate(d)), list(enumerate(want)))
            with self.assertRaises(ValueError):
                max(cases[0][0])
            self.assertEqual(sum(cases[0][0]), 0)
            self.assertIs(any(cases[1][0]), False)

    def test_list_subclass_source(self):
        class L(list):
            pass

        class Rev(list):
            def __iter__(self):
                return iter(list.__getitem__(self, slice(None, None, -1)))

        d, r = D(L([1, 2, 3])), D(Rev([1, 2, 3]))
        for i in range(N):
            self.assertEqual(sum(d), 6)
            self.assertEqual(list(d), [1, 2, 3])
            self.assertEqual(list(r), [3, 2, 1])
            self.assertEqual([*r], [3, 2, 1])
            self.assertEqual(sorted(r), [1, 2, 3])
            out = []
            out.extend(r)
            self.assertEqual(out, [3, 2, 1])


class Calls(unittest.TestCase):
    def test_one_iter_call_each(self):
        c = Counting([1, 2, 3])
        Counting.calls = Counting.lens = 0
        for i in range(N):
            sum(c)
            max(c)
            any(c)
            sorted(c)
            set(c)
            [*c]
            [].extend(c)
            ",".join(Counting(["a"]))
            list(enumerate(c))
            list(zip(c, c))
        self.assertEqual(Counting.calls, N * 11)

    def test_length_hint_calls(self):
        c = Counting([1, 2, 3])
        for name, f, want in [
            ("sum", sum, 0),
            ("any", any, 0),
            ("all", all, 0),
            ("list", list, 1),
            ("sorted", sorted, 1),
        ]:
            Counting.lens = 0
            for i in range(N):
                f(c)
            self.assertEqual(Counting.lens, N * want, name)

    def test_method_replaced(self):
        class R:
            def __init__(self, items):
                self.items = items

            def __iter__(self):
                return iter(self.items)

        r = R([1, 2, 3])
        got = []
        for i in range(N):
            if i == N // 2:
                R.__iter__ = lambda self: iter([10])
            got.append((sum(r), list(r), [*r], max(r)))
        self.assertEqual(got[0], (6, [1, 2, 3], [1, 2, 3], 3))
        self.assertEqual(got[N // 2 - 1], (6, [1, 2, 3], [1, 2, 3], 3))
        self.assertEqual(got[N // 2], (10, [10], [10], 10))
        self.assertEqual(got[-1], (10, [10], [10], 10))

    def test_instance_attribute_does_not_shadow(self):
        d = D([1, 2])
        d.__iter__ = lambda: iter([9])
        for i in range(N):
            self.assertEqual(sum(d), 3)
            self.assertEqual(list(d), [1, 2])

    def test_items_replaced(self):
        d = D([1, 2])
        seen = []
        for i in range(N):
            if i % 2:
                d.items = (i, i)
            else:
                d.items = [i]
            seen.append(sum(d) + len(list(d)) + len([*d]))
        self.assertEqual(seen, [(2 * i + 4) if i % 2 else (i + 2) for i in range(N)])

    def test_shared_and_started_iterators(self):
        class Shared:
            def __init__(self, items):
                self.it = iter(items)

            def __iter__(self):
                return self.it

        class Started:
            def __init__(self, items):
                self.items = items

            def __iter__(self):
                it = iter(self.items)
                next(it)
                return it

        st = Started([5, 6, 7])
        for i in range(N):
            s = Shared([1, 2, 3])
            self.assertEqual(sum(s), 6)
            self.assertEqual(sum(s), 0)
            self.assertEqual(list(s), [])
            s = Shared([1, 2, 3])
            self.assertEqual(next(iter(s)), 1)
            self.assertEqual(list(s), [2, 3])
            self.assertEqual(sum(st), 13)
            self.assertEqual(list(st), [6, 7])
            self.assertEqual([*st], [6, 7])
            self.assertEqual(sorted(st), [6, 7])

    def test_not_iterators(self):
        class Bad:
            def __iter__(self):
                return 5

        b = Bad()
        for f in (sum, list, sorted, max, set, lambda v: [*v], lambda v: [].extend(v)):
            for i in range(60):
                with self.assertRaises(TypeError):
                    f(b)

    def test_messages_match_the_sequence(self):
        def message(f, arg):
            try:
                f(arg)
            except TypeError as e:
                return str(e)
            return None

        mixed = [1, "a"]
        d = D(mixed)
        for i in range(120):
            for f in (sum, sorted, max, min, "".join):
                want = message(f, mixed)
                self.assertIsNotNone(want)
                self.assertEqual(message(f, d), want)
            self.assertEqual(message(set, D([[1]])), message(set, [[1]]))


class Loops(unittest.TestCase):
    def test_for_and_iter(self):
        d, e = D([1, 2, 3]), DL((4, 5))
        total = 0
        for i in range(N):
            for v in d:
                total += v
            for v in e:
                total += v
            it = iter(d)
            total += next(it) + next(it)
            self.assertEqual(list(it), [3])
            self.assertIsNot(iter(d), iter(d))
            self.assertEqual(type(iter(e)), type(iter(())))
            self.assertEqual(next(iter(e)), 4)
        self.assertEqual(total, N * (6 + 9 + 3))

    def test_cursor_sees_later_appends(self):
        for i in range(N):
            xs = [1]
            d = D(xs)
            seen = []
            for v in d:
                seen.append(v)
                if len(xs) < 4:
                    xs.append(v + 1)
            self.assertEqual(seen, [1, 2, 3, 4])
            it = iter(d)
            xs.append(9)
            self.assertEqual(list(it), [1, 2, 3, 4, 9])

    def test_break_and_else(self):
        d = D([1, 2, 3])
        log = []
        for i in range(N):
            for v in d:
                if v == 2:
                    break
            else:
                log.append("else")
            for v in d:
                pass
            else:
                log.append(v)
        self.assertEqual(log, [3] * N)

    def test_temporary_in_a_loop(self):
        total = 0
        for i in range(N):
            for v in D([i, 1]):
                total += v
            a, b = D((i, 2))
            total += a + b
        self.assertEqual(total, N * 3 + 2 * sum(range(N)))


class Membership(unittest.TestCase):
    def test_values(self):
        d, e = D([3, 1, 4]), DL(("a", "b"))
        hits = 0
        for i in range(N):
            hits += (4 in d) + (9 in d) + (i % 5 in d) + ("b" in e) + ("z" not in e)
            hits += 4 in D([i, 4])
        self.assertEqual(hits, N * 4 + sum(1 for i in range(N) if i % 5 in (3, 1, 4)))

    def test_python_eq_is_asked_in_order(self):
        asked = []

        class K:
            def __init__(self, v):
                self.v = v

            def __eq__(self, other):
                asked.append(self.v)
                return self.v == other

        d = D([K(1), K(2), K(3)])
        for i in range(N):
            del asked[:]
            self.assertIs(2 in d, True)
            self.assertEqual(asked, [1, 2])
            del asked[:]
            self.assertIs(7 not in d, True)
            self.assertEqual(asked, [1, 2, 3])

    def test_contains_added_later(self):
        class W:
            def __init__(self, items):
                self.items = items

            def __iter__(self):
                return iter(self.items)

        w = W([1, 2])
        got = []
        for i in range(N):
            if i == N // 2:
                W.__contains__ = lambda self, x: x == "magic"
            got.append((1 in w, "magic" in w))
        self.assertEqual(got[: N // 2], [(True, False)] * (N // 2))
        self.assertEqual(got[N // 2 :], [(False, True)] * (N - N // 2))

    def test_raising_comparison(self):
        class Bad:
            def __eq__(self, other):
                raise KeyError("eq")

        d = D([Bad()])
        for i in range(N):
            with self.assertRaises(KeyError):
                1 in d


class Bindings(unittest.TestCase):
    def test_module_global_named_iter(self):
        ns = {}
        exec(
            "def iter(x):\n"
            "    return _real([42])\n"
            "class S:\n"
            "    def __init__(self, items):\n"
            "        self.items = items\n"
            "    def __iter__(self):\n"
            "        return iter(self.items)\n",
            ns,
        )
        ns["_real"] = iter
        s = ns["S"]([1, 2, 3])
        for i in range(N):
            self.assertEqual(sum(s), 42)
            self.assertEqual(list(s), [42])
            self.assertEqual([*s], [42])
            self.assertIs(42 in s, True)
            self.assertIs(1 in s, False)

    def test_global_shadowed_later(self):
        ns = {}
        exec(
            "class S:\n"
            "    def __init__(self, items):\n"
            "        self.items = items\n"
            "    def __iter__(self):\n"
            "        return iter(self.items)\n",
            ns,
        )
        s = ns["S"]([1, 2, 3])
        real = iter
        got = []
        for i in range(N):
            if i == N // 2:
                ns["iter"] = lambda x: real([7])
            got.append((sum(s), list(s), 7 in s, sorted(s)))
        self.assertEqual(got[N // 2 - 1], (6, [1, 2, 3], False, [1, 2, 3]))
        self.assertEqual(got[N // 2], (7, [7], True, [7]))
        self.assertEqual(got[-1], (7, [7], True, [7]))

    def test_builtin_replaced(self):
        import builtins

        d = D([1, 2, 3])
        real = builtins.iter
        got = []
        try:
            for i in range(N):
                if i == N // 2:
                    builtins.iter = lambda x: real((5, 5))
                got.append((sum(d), tuple(d), [*d]))
        finally:
            builtins.iter = real
        self.assertEqual(got[N // 2 - 1], (6, (1, 2, 3), [1, 2, 3]))
        self.assertEqual(got[N // 2], (10, (5, 5), [5, 5]))
        self.assertEqual(sum(d), 6)

    def test_attribute_kinds(self):
        class Prop:
            reads = 0

            @property
            def items(self):
                Prop.reads += 1
                return [1, 2]

            def __iter__(self):
                return iter(self.items)

        class Hook:
            def __getattr__(self, name):
                if name == "items":
                    return (3, 4)
                raise AttributeError(name)

            def __iter__(self):
                return iter(self.items)

        class Slots:
            __slots__ = ("items",)

            def __init__(self, items):
                self.items = items

            def __iter__(self):
                return iter(self.items)

        class OnClass:
            items = [5, 6]

            def __iter__(self):
                return iter(self.items)

        p, h, sl, c = Prop(), Hook(), Slots([7, 8]), OnClass()
        for i in range(N):
            self.assertEqual(sum(p), 3)
            self.assertEqual(list(h), [3, 4])
            self.assertEqual([*sl], [7, 8])
            self.assertEqual(sorted(c), [5, 6])
            self.assertIs(8 in sl, True)
            self.assertIs(3 in h, True)
        self.assertEqual(Prop.reads, N)
        c.items = (9,)
        self.assertEqual(list(c), [9])

    def test_getattribute_is_asked(self):
        class Watched:
            reads = 0

            def __init__(self, items):
                self.items = items

            def __getattribute__(self, name):
                if name == "items":
                    Watched.reads += 1
                    return [object.__getattribute__(self, name)[0]] * 2
                return object.__getattribute__(self, name)

            def __iter__(self):
                return iter(self.items)

        w = Watched([4, 5, 6])
        for i in range(N):
            self.assertEqual(sum(w), 8)
            self.assertEqual(list(w), [4, 4])
            a, b = w
            self.assertEqual((a, b), (4, 4))
            self.assertEqual([v for v in w], [4, 4])
            self.assertIs(5 in w, False)
        self.assertEqual(Watched.reads, N * 5)

    def test_inherited_and_changed_base(self):
        class Base:
            def __init__(self, items):
                self.items = items

            def __iter__(self):
                return iter(self.items)

        class Child(Base):
            pass

        c = Child([1, 2, 3])
        seen = []
        for i in range(N):
            if i == N // 2:
                Base.__iter__ = lambda self: iter(self.items[::-1])
            seen.append(list(c)[0] + sum(c) + max(c))
            for v in c:
                seen.append(v)
                break
        half = N // 2
        self.assertEqual(seen, [10, 1] * half + [12, 3] * (N - half))

    def test_len_that_disagrees(self):
        class Short:
            def __init__(self, items):
                self.items = items
                self.other = [0]

            def __iter__(self):
                return iter(self.items)

            def __len__(self):
                return len(self.other)

        class Fixed(D):
            def __len__(self):
                return 99

        class Negative(D):
            def __len__(self):
                return -1

        s, f, n = Short([1, 2, 3]), Fixed([1, 2]), Negative([1])
        for i in range(N):
            self.assertEqual(list(s), [1, 2, 3])
            self.assertEqual(tuple(f), (1, 2))
            self.assertEqual([*f], [1, 2])
            self.assertEqual(sum(n), 1)
            with self.assertRaises(ValueError):
                list(n)


class Lifetimes(unittest.TestCase):
    def test_temporary_wrappers(self):
        log = []

        class T:
            def __init__(self, items):
                self.items = items

            def __iter__(self):
                return iter(self.items)

            def __del__(self):
                log.append("del")

        def run(i):
            log.append(sum(T([i, 1])))
            log.append("after")
            log.append([*T([i])])
            log.append("after")
            log.append(list(T((i,))))
            log.append("after")
            out = []
            out.extend(T([i]))
            log.append(out)
            log.append("after")

        for i in range(N):
            del log[:]
            run(i)
            self.assertEqual(
                log,
                ["del", i + 1, "after"] + ["del", [i], "after"] * 3,
            )

    def test_extend_over_another_list(self):
        xs = [1, 2]
        d = D(xs)
        ys = []
        for i in range(N):
            ys.extend(d)
        self.assertEqual(len(ys), 2 * N)
        self.assertEqual(xs, [1, 2])

    def test_mutation_while_iterating(self):
        class Falsy:
            asked = 0

            def __init__(self, target):
                self.target = target

            def __bool__(self):
                Falsy.asked += 1
                if len(self.target) < 4:
                    self.target.append(Falsy(self.target))
                return False

        class Adds:
            def __init__(self, target, v):
                self.target, self.v = target, v

            def __radd__(self, other):
                if len(self.target) < 4:
                    self.target.append(Adds(self.target, 10))
                return other + self.v

        for i in range(N):
            xs = []
            xs.extend([Falsy(xs), Falsy(xs)])
            Falsy.asked = 0
            self.assertIs(any(D(xs)), False)
            self.assertEqual((Falsy.asked, len(xs)), (4, 4))
            ys = []
            ys.extend([Adds(ys, 1), Adds(ys, 1)])
            self.assertEqual(sum(D(ys)), 22)
            d = D([1, 2])
            got = [(d.items.append(9) if len(d.items) < 4 else None, j, v)[1:]
                   for j, v in enumerate(d)]
            self.assertEqual(got, [(0, 1), (1, 2), (2, 9), (3, 9)])
            d = D([1, 2])
            got = [(d.items.append(9) if len(d.items) < 4 else None, a)[1]
                   for a, b in zip(d, "abcdef")]
            self.assertEqual(got, [1, 2, 9, 9])

    def test_result_is_a_new_container(self):
        xs = [1, 2, 3]
        t = (1, 2, 3)
        d, e = D(xs), D(t)
        for i in range(N):
            got = list(d)
            self.assertIsNot(got, xs)
            got.append(4)
            self.assertEqual(xs, [1, 2, 3])
            self.assertEqual(tuple(e), t)
            self.assertIsNot(sorted(d), xs)
            self.assertIsNot([*d], xs)


class Traced(unittest.TestCase):
    def test_iter_calls_are_seen(self):
        d = D([1, 2, 3])

        def run():
            return sum(d) + len(list(d)) + len([*d]) + max(d)

        for i in range(N):
            run()
        calls = []

        def tracer(frame, event, arg):
            if event == "call":
                calls.append(frame.f_code.co_name)
            return None

        sys.settrace(tracer)
        try:
            got = run()
        finally:
            sys.settrace(None)
        self.assertEqual(got, 6 + 3 + 3 + 3)
        self.assertEqual(calls, ["run", "__iter__", "__iter__", "__iter__", "__iter__"])
        self.assertEqual(run(), 15)


class Unpacking(unittest.TestCase):
    def test_values(self):
        d, e = D([1, 2, 3]), DL((4, 5))
        total = 0
        for i in range(N):
            a, b, c = d
            x, y = e
            total += a + b + c + x + y
            (p, q), r = D([(i, 1), 2])
            total += p - i + q + r
        self.assertEqual(total, N * 18)

    def test_wrong_lengths(self):
        d = D([1, 2, 3])
        for i in range(N):
            with self.assertRaises(ValueError) as few:
                a, b, c, e = d
            with self.assertRaises(ValueError) as many:
                a, b = d
            if i in (0, N - 1):
                self.assertEqual(
                    str(few.exception), "not enough values to unpack (expected 4, got 3)"
                )
                self.assertEqual(str(many.exception), "too many values to unpack (expected 2)")

    def test_changing_lengths(self):
        d = D([1, 2])
        ok = bad = 0
        for i in range(N):
            d.items = [i, i] if i % 3 else [i]
            try:
                a, b = d
                ok += a == b == i
            except ValueError:
                bad += 1
        self.assertEqual((ok, bad), (N - (N + 2) // 3, (N + 2) // 3))

    def test_shared_iterator_is_consumed(self):
        class Shared:
            def __init__(self, items):
                self.it = iter(items)

            def __iter__(self):
                return self.it

        for i in range(N):
            s = Shared([1, 2, 3, 4])
            a, b = Shared([i, 2])
            self.assertEqual((a, b), (i, 2))
            with self.assertRaises(ValueError):
                a, b = s
            self.assertEqual(list(s), [4])

    def test_starred(self):
        d = D([1, 2, 3, 4])
        for i in range(N):
            a, *rest = d
            *init, z = d
            self.assertEqual((a, rest, init, z), (1, [2, 3, 4], [1, 2, 3], 4))


def count_to(n):
    for i in range(n):
        yield i


def letters(xs):
    for x in xs:
        yield x


class GeneratorAdapters(unittest.TestCase):
    def test_enumerate_to_the_end(self):
        total = 0
        for i in range(N):
            for j, v in enumerate(count_to(4)):
                total += j + v
            for j, v in enumerate(letters([1, 2, 3]), 10):
                total += j * v
        self.assertEqual(total, N * (12 + 68))

    def test_zip_ends_with_either_source(self):
        xs = [1, 2, 3]
        total = 0
        for i in range(N):
            for a, b in zip(count_to(5), xs):
                total += a * b
            for a, b in zip(xs, count_to(2)):
                total += a + b
            for a, b in zip(count_to(2), letters(xs)):
                total += a + b
            for a, b in zip(letters(xs), count_to(7)):
                total += a * b
        self.assertEqual(total, N * (8 + 4 + 4 + 8))

    def test_else_and_after(self):
        log = []
        for i in range(N):
            for j, v in enumerate(count_to(2)):
                pass
            else:
                log.append(j)
            for a, b in zip(count_to(3), "ab"):
                if a == 5:
                    break
            else:
                log.append(b)
        self.assertEqual(log, [1, "b"] * N)

    def test_generator_is_finished_afterwards(self):
        for i in range(N):
            g = count_to(3)
            for j, v in enumerate(g):
                pass
            self.assertIsNone(g.gi_frame)
            self.assertEqual(list(g), [])
            g, h = count_to(2), count_to(5)
            for a, b in zip(g, h):
                pass
            self.assertIsNone(g.gi_frame)
            self.assertEqual(next(h), 2)
            g, h = count_to(5), count_to(2)
            for a, b in zip(g, h):
                pass
            self.assertIsNone(h.gi_frame)
            self.assertEqual(next(g), 3)

    def test_held_adapter(self):
        for i in range(N):
            e = enumerate(count_to(2))
            for j, v in e:
                pass
            self.assertEqual(list(e), [])
            with self.assertRaises(StopIteration):
                next(e)
            z = zip(count_to(1), [7, 8])
            for a, b in z:
                pass
            self.assertEqual(list(z), [])

    def test_item_lost_at_the_second_source_end(self):
        class Tag:
            alive = 0

            def __init__(self):
                Tag.alive += 1

            def __del__(self):
                Tag.alive -= 1

        def tags():
            while True:
                yield Tag()

        for i in range(N):
            g = tags()
            n = 0
            for t, v in zip(g, count_to(3)):
                n += 1
            del t
            self.assertEqual(n, 3)
            self.assertEqual(Tag.alive, 0)
            g.close()

    def test_return_values_and_finally(self):
        log = []

        def closing(n):
            try:
                for i in range(n):
                    yield i
            finally:
                log.append("closed")
            return "done"

        for i in range(N):
            del log[:]
            for j, v in enumerate(closing(2)):
                log.append(v)
            log.append("after")
            for a, b in zip(closing(1), "xyz"):
                log.append(b)
            log.append("end")
            self.assertEqual(log, [0, 1, "closed", "after", "x", "closed", "end"])

    def test_raising_at_the_end(self):
        def failing(n):
            for i in range(n):
                yield i
            raise KeyError(n)

        seen = 0
        for i in range(N):
            try:
                for j, v in enumerate(failing(2)):
                    seen += v
            except KeyError as e:
                seen += e.args[0]
            try:
                for a, b in zip("abcdef", failing(1)):
                    seen += b
            except KeyError as e:
                seen += 10 * e.args[0]
        self.assertEqual(seen, N * (1 + 2 + 10))

    def test_generator_dies_with_its_finalizer(self):
        log = []

        class Guard:
            def __del__(self):
                log.append("guard")

        def guarded(n):
            g = Guard()
            for i in range(n):
                yield i

        for i in range(N):
            del log[:]
            for j, v in enumerate(guarded(2)):
                pass
            log.append("after")
            for a, b in zip(guarded(1), [1, 2]):
                pass
            log.append("end")
            self.assertEqual(log, ["guard", "after", "guard", "end"])


class AnyAll(unittest.TestCase):
    def test_sequences(self):
        class Truth:
            asked = 0

            def __init__(self, v):
                self.v = v

            def __bool__(self):
                Truth.asked += 1
                return self.v

        class Sized:
            def __init__(self, n):
                self.n = n

            def __len__(self):
                return self.n

        cases = [
            ([], False, True),
            ((), False, True),
            ([0, "", None, 0.0, False], False, False),
            ((1, "a", 2.5, True), True, True),
            ([0, 0, 3], True, False),
            ((1, 1, 0), True, False),
            ([[], {}, ()], False, False),
            ([[0], {1: 2}], True, True),
            ([Sized(0), Sized(2)], True, False),
            ((Truth(False), Truth(True), Truth(False)), True, False),
            ([float("nan"), 0], True, False),
            ([10**30, 0], True, False),
            ([b"", bytearray()], False, False),
        ]
        for i in range(N):
            for seq, want_any, want_all in cases:
                self.assertIs(any(seq), want_any)
                self.assertIs(all(seq), want_all)
        Truth.asked = 0
        seq = [Truth(False), Truth(True), Truth(False)]
        for i in range(N):
            any(seq)
            all(seq)
        self.assertEqual(Truth.asked, N * 3)

    def test_list_changes_under_the_test(self):
        class Grow:
            def __init__(self, target):
                self.target = target

            def __bool__(self):
                if len(self.target) < 5:
                    self.target.append(Grow(self.target))
                return False

        class Shrink:
            def __init__(self, target):
                self.target = target

            def __bool__(self):
                del self.target[1:]
                return True

        for i in range(N):
            xs = []
            xs.append(Grow(xs))
            self.assertIs(any(xs), False)
            self.assertEqual(len(xs), 5)
            ys = []
            ys.extend([Shrink(ys), 0, 0])
            self.assertIs(all(ys), True)
            self.assertEqual(len(ys), 1)

    def test_raising_truth(self):
        class Bad:
            def __bool__(self):
                raise KeyError("truth")

        class NotBool:
            def __bool__(self):
                return 1

        for i in range(N):
            with self.assertRaises(KeyError):
                any([0, Bad()])
            self.assertIs(any([1, Bad()]), True)
            with self.assertRaises(TypeError):
                all((NotBool(),))


class NativeDrains(unittest.TestCase):
    def test_cursors(self):
        xs, t = [3, 1, 2], (5, 4)
        for i in range(N):
            self.assertEqual(sum(iter(xs)), 6)
            self.assertEqual(min(iter(xs)), 1)
            self.assertEqual(max(iter(t)), 5)
            self.assertEqual(tuple(iter(t)), t)
            self.assertEqual(list(iter(range(3))), [0, 1, 2])
            self.assertEqual(sorted(iter(xs)), [1, 2, 3])
            it = iter(xs)
            next(it)
            self.assertEqual(list(it), [1, 2])
            self.assertEqual(list(it), [])
            self.assertEqual(tuple(reversed(xs)), (2, 1, 3))
            self.assertEqual(list(iter({1: 2})), [1])

    def test_dict_changed_under_a_drain(self):
        for i in range(60):
            d = {1: 2, 3: 4}
            it = iter(d)
            next(it)
            d[5] = 6
            with self.assertRaises(RuntimeError):
                list(it)
            s = {1, 2}
            it = iter(s)
            next(it)
            s.add(3)
            with self.assertRaises(RuntimeError):
                sum(it)

    def test_list_grows_under_a_drain(self):
        for i in range(N):
            xs = [1, 2]
            it = iter(xs)
            self.assertEqual(next(it), 1)
            xs.append(3)
            self.assertEqual(sum(it), 5)
            xs.append(4)
            self.assertEqual(list(it), [])


if __name__ == "__main__":
    unittest.main()
