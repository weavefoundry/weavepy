"""Wide ints up to 128 bits, bound __contains__, many-group matches, random
state reads, an attribute dict's own __dict__, builtin generic aliases,
writelines, item stores and membership tests in loops, identity equality,
IntEnum arithmetic, and reads of function and module attributes."""

import collections.abc
import enum
import functools
import random
import re
import types
import unittest
import keyword


class WideIntTextTest(unittest.TestCase):
    VALUES = [
        2**63 - 1, 2**63, 2**63 + 1, 2**64 - 1, 2**64, 2**64 + 1,
        10**18, 10**19, 10**20, 10**27 - 1, 10**27, 10**36, 10**38,
        2**96, 2**127 - 1, 2**127, 2**127 + 1, 2**128 - 1, 2**128,
        2**128 + 1, 10**39, 10**45 - 1, 10**45, 2**200, 123456789 * 10**9,
        1000000000 ** 2, 1000000000 ** 3, 1000000000 ** 4 + 7,
    ]

    def digits(self, n):
        # Decimal text by repeated division, independent of str().
        if n == 0:
            return "0"
        sign = "-" if n < 0 else ""
        n = abs(n)
        out = []
        while n:
            n, r = divmod(n, 10)
            out.append("0123456789"[r])
        return sign + "".join(reversed(out))

    def test_str_and_repr(self):
        for v in self.VALUES:
            for n in (v, -v):
                want = self.digits(n)
                self.assertEqual(str(n), want)
                self.assertEqual(repr(n), want)
                self.assertEqual("%s" % n, want)
                self.assertEqual("%d" % n, want)
                self.assertEqual(f"{n}", want)
                self.assertEqual(format(n), want)
                self.assertEqual(int(str(n)), n)

    def test_str_in_containers(self):
        v = 2**100
        self.assertEqual(str([v, -v]), "[%s, -%s]" % (self.digits(v), self.digits(v)))
        self.assertEqual(repr((v,)), "(%s,)" % self.digits(v))
        self.assertEqual(str({v: 1}), "{%s: 1}" % self.digits(v))

    def test_subclass_str(self):
        class Wide(int):
            pass

        class Named(int):
            def __str__(self):
                return "named"

        self.assertEqual(str(Wide(2**70)), self.digits(2**70))
        self.assertEqual(repr(Wide(-(2**70))), self.digits(-(2**70)))
        self.assertEqual(str(Named(2**70)), "named")
        self.assertEqual(repr(Named(2**70)), self.digits(2**70))

    def test_digit_limit_still_applies(self):
        import sys
        if not hasattr(sys, "set_int_max_str_digits"):
            self.skipTest("no digit limit")
        old = sys.get_int_max_str_digits()
        try:
            sys.set_int_max_str_digits(640)
            self.assertEqual(len(str(10**39)), 40)
            with self.assertRaises(ValueError):
                str(10**700)
        finally:
            sys.set_int_max_str_digits(old)


class WideIntArithmeticTest(unittest.TestCase):
    EDGES = [
        0, 1, -1, 7, -7, 2**31, 2**62, 2**63 - 1, 2**63, -(2**63), -(2**63) - 1,
        2**64 - 1, 2**64, 2**65 + 3, 10**20, -(10**20), 2**126, 2**127 - 1,
        2**127, -(2**127), -(2**127) - 1, 2**128 - 1, 2**128, -(2**128), 2**130 + 5,
    ]

    def by_parts(self, n):
        # (sign, list of 16-bit digits), independent of the arithmetic.
        sign = -1 if n < 0 else 1
        n = abs(n)
        out = []
        while n:
            out.append(n & 0xFFFF)
            n >>= 16
        return sign, out

    def test_add_sub_roundtrip(self):
        for a in self.EDGES:
            for b in self.EDGES:
                s = a + b
                self.assertEqual(s - b, a, (a, b))
                self.assertEqual(s - a, b, (a, b))
                self.assertEqual(b + a, s)
                self.assertEqual(a - b, -(b - a))
                self.assertEqual((a + b) + (-b), a)

    def test_mul_divmod_roundtrip(self):
        for a in self.EDGES:
            for b in self.EDGES:
                p = a * b
                self.assertEqual(p, b * a)
                if b:
                    self.assertEqual(p // b, a, (a, b))
                    self.assertEqual(p % b, 0, (a, b))
                    q, r = a // b, a % b
                    self.assertEqual(q * b + r, a, (a, b))
                    if r:
                        self.assertEqual(r < 0, b < 0, (a, b))
                        self.assertLess(abs(r), abs(b))
                    self.assertEqual(divmod(a, b), (q, r))

    def test_known_values(self):
        self.assertEqual(str(10**20 + 10**20), "200000000000000000000")
        self.assertEqual(str(2**64 + 2**64), "36893488147419103232")
        self.assertEqual(str(2**127 + 2**127), "340282366920938463463374607431768211456")
        self.assertEqual(str(-(2**127) - 2**127), "-340282366920938463463374607431768211456")
        self.assertEqual(str(-(2**127) + 2**127), "0")
        self.assertEqual(str((2**64) * (2**63)), "170141183460469231731687303715884105728")
        self.assertEqual(str(-(2**64) * (2**63)), "-170141183460469231731687303715884105728")
        self.assertEqual(str((2**64) * (2**64)), "340282366920938463463374607431768211456")
        self.assertEqual(str((10**20) // 7), "14285714285714285714")
        self.assertEqual(str(-(10**20) // 7), "-14285714285714285715")
        self.assertEqual(str((10**20) % -7), "-5")
        self.assertEqual(str(-(10**20) % 7), "5")
        self.assertEqual(str(-(2**127) // -1), "170141183460469231731687303715884105728")
        self.assertEqual(-(2**127) % -1, 0)
        self.assertEqual(type(2**64 - 2**64), int)
        self.assertEqual(2**64 - 2**64 + 5, 5)

    def test_results_demote_and_hash(self):
        big = 2**70
        small = big - big + 12
        self.assertEqual(small, 12)
        self.assertEqual({12: "x"}[small], "x")
        self.assertEqual(hash(big - (big - 3)), hash(3))
        self.assertIs(type(big // big), int)
        self.assertEqual([0, 1, 2][big // big], 1)

    def test_compare_and_sort(self):
        vs = sorted(self.EDGES)
        for x, y in zip(vs, vs[1:]):
            self.assertLess(x, y)
            self.assertGreater(y, x)
            self.assertNotEqual(x, y)
            self.assertLessEqual(x, y)
        self.assertEqual(min(self.EDGES), -(2**128))
        self.assertEqual(max(self.EDGES), 2**130 + 5)

    def test_loop_accumulates(self):
        total = 0
        step = 10**19
        for _ in range(40):
            total += step
        self.assertEqual(str(total), "4" + "0" * 20)
        prod = 1
        for _ in range(8):
            prod *= 10**5
        self.assertEqual(str(prod), "1" + "0" * 40)
        self.assertEqual(self.by_parts(2**64 + 1), (1, [1, 0, 0, 0, 1]))


class BoundContainsTest(unittest.TestCase):
    def test_frozenset_bound(self):
        has = frozenset(["if", "else", "for"]).__contains__
        self.assertEqual([has(w) for w in ("if", "x", "for", 3, None)],
                         [True, False, True, False, False])
        self.assertEqual(list(filter(has, ["a", "if", "b", "else"])), ["if", "else"])
        self.assertTrue(keyword.iskeyword("while"))
        self.assertFalse(keyword.iskeyword("whale"))
        self.assertFalse(keyword.iskeyword(5))

    def test_set_and_dict_bound(self):
        s = {1, 2, 3}
        d = {"a": 1}
        has_s, has_d = s.__contains__, d.__contains__
        out = []
        for i in range(5):
            out.append((has_s(i), has_d("a"), has_d(i)))
        self.assertEqual(out[0], (False, True, False))
        self.assertEqual(out[1], (True, True, False))
        s.add(0)
        d[4] = 4
        self.assertTrue(has_s(0))
        self.assertTrue(has_d(4))

    def test_python_hash_and_eq_run(self):
        calls = []

        class K:
            def __init__(self, v):
                self.v = v

            def __hash__(self):
                calls.append("hash")
                return hash(self.v)

            def __eq__(self, other):
                calls.append("eq")
                return isinstance(other, K) and other.v == self.v

        has = frozenset([K(1), K(2)]).__contains__
        calls.clear()
        results = [has(K(1)) for _ in range(4)] + [has(K(9))]
        self.assertEqual(results, [True, True, True, True, False])
        self.assertEqual(calls.count("hash"), 5)
        self.assertGreaterEqual(calls.count("eq"), 4)

    def test_unhashable_raises(self):
        has = {1, 2}.__contains__
        for _ in range(3):
            with self.assertRaises(TypeError):
                has([1])
        has_d = {}.__contains__
        with self.assertRaises(TypeError):
            has_d({})

    def test_wrong_arity(self):
        has = frozenset([1]).__contains__
        with self.assertRaises(TypeError):
            has()
        with self.assertRaises(TypeError):
            has(1, 2)

    def test_subclass_with_override(self):
        class Loud(frozenset):
            def __contains__(self, item):
                return "loud"

        f = Loud([1])
        self.assertEqual(f.__contains__(5), "loud")
        self.assertIs(frozenset.__contains__(f, 1), True)
        self.assertIs(frozenset.__contains__(f, 5), False)


class ManyGroupsTest(unittest.TestCase):
    def check(self, n):
        pat = re.compile("".join("(%s)" % chr(ord("a") + i % 26) for i in range(n)))
        text = "".join(chr(ord("a") + i % 26) for i in range(n))
        for _ in range(3):
            m = pat.match(text)
            self.assertEqual(m.span(), (0, n))
            self.assertEqual(m.groups(), tuple(text))
            for g in range(1, n + 1):
                self.assertEqual(m.span(g), (g - 1, g))
                self.assertEqual(m.group(g), text[g - 1])
                self.assertEqual(m[g], text[g - 1])
            self.assertEqual(m.lastindex, n)
            self.assertEqual(m.regs, ((0, n),) + tuple((i, i + 1) for i in range(n)))

    def test_group_counts(self):
        for n in (1, 2, 5, 6, 7, 9, 14, 15, 16, 17, 20, 33, 40):
            self.check(n)

    def test_unmatched_groups(self):
        pat = re.compile(r"(a)?(b)?(c)?(d)?(e)?(f)?(g)?(h)?(i)?(j)?")
        m = pat.match("acegi")
        self.assertEqual(m.groups(), ("a", None, "c", None, "e", None, "g", None, "i", None))
        self.assertEqual(m.span(2), (-1, -1))
        self.assertEqual(m.span(9), (4, 5))
        self.assertEqual(m.lastindex, 9)
        self.assertEqual(m.regs[10], (-1, -1))
        m = pat.match("")
        self.assertEqual(m.groups(), (None,) * 10)
        self.assertIsNone(m.lastindex)
        self.assertEqual(m.span(), (0, 0))

    def test_log_line(self):
        rx = re.compile(r"(\d{4})-(\d\d)-(\d\d) (\d\d):(\d\d):(\d\d) (\w+) (\w+) from ([\d.]+)")
        m = rx.match("2026-05-07 13:02:09 INFO user7 from 10.0.7.21")
        self.assertEqual(m.groups(), ("2026", "05", "07", "13", "02", "09", "INFO", "user7", "10.0.7.21"))
        self.assertEqual(m.group(1, 7, 9), ("2026", "INFO", "10.0.7.21"))
        self.assertEqual(m.span(9), (36, 45))
        self.assertEqual(m.end(), 45)

    def test_search_and_finditer_spans(self):
        rx = re.compile(r"(\w)(\w)(\w)(\w)(\w)(\w)(\w)")
        spans = [m.span(7) for m in rx.finditer("abcdefg hijklmn opqrstu")]
        self.assertEqual(spans, [(6, 7), (14, 15), (22, 23)])
        m = rx.search("  abcdefg")
        self.assertEqual((m.start(1), m.end(7)), (2, 9))


class RandomStateTest(unittest.TestCase):
    def test_sequence_is_reproducible(self):
        a, b = random.Random(7), random.Random(7)
        xs = [a.random() for _ in range(700)]
        ys = [b.random() for _ in range(700)]
        self.assertEqual(xs, ys)
        self.assertTrue(all(0.0 <= x < 1.0 for x in xs))
        self.assertGreater(len(set(xs)), 690)

    def test_known_first_values(self):
        r = random.Random(12345)
        self.assertEqual(r.getrandbits(32), 1789368711)
        r = random.Random(0)
        self.assertEqual(r.getrandbits(32), 3626764237)

    def test_state_round_trip(self):
        r = random.Random(3)
        for _ in range(10):
            r.random()
        state = r.getstate()
        first = [r.random() for _ in range(5)] + [r.randrange(0, 100, 5) for _ in range(5)]
        r.setstate(state)
        again = [r.random() for _ in range(5)] + [r.randrange(0, 100, 5) for _ in range(5)]
        self.assertEqual(first, again)

    def test_interleaved_methods(self):
        a, b = random.Random(99), random.Random(99)
        got = []
        want = []
        for i in range(50):
            got.append((a.random(), a.getrandbits(40), a.randrange(10), a.randint(1, 6)))
        for i in range(50):
            want.append((b.random(), b.getrandbits(40), b.randrange(10), b.randint(1, 6)))
        self.assertEqual(got, want)

    def test_subclass_without_init(self):
        class Lazy(random.Random):
            def __init__(self):
                pass

        r = Lazy()
        x = r.random()
        self.assertTrue(0.0 <= x < 1.0)
        r.seed(5)
        self.assertEqual(r.random(), random.Random(5).random())

    def test_instances_are_independent(self):
        a, b = random.Random(1), random.Random(2)
        xs = [a.random() for _ in range(5)]
        [b.random() for _ in range(100)]
        c = random.Random(1)
        self.assertEqual(xs, [c.random() for _ in range(5)])


class AttrDictSelfTest(unittest.TestCase):
    def make(self):
        class AttrDict(dict):
            def __init__(self, *a, **k):
                super().__init__(*a, **k)
                self.__dict__ = self

        return AttrDict

    def test_dict_is_self(self):
        d = self.make()(a=1)
        self.assertIs(d.__dict__, d)
        self.assertIs(vars(d), d)
        d.b = 2
        self.assertEqual(d["b"], 2)
        d["c"] = 3
        self.assertEqual(d.c, 3)
        self.assertEqual(sorted(d.__dict__), ["a", "b", "c"])
        self.assertIs(type(d.__dict__), type(d))

    def test_plain_instance_dict_is_dict(self):
        class P:
            pass

        p = P()
        p.x = 1
        self.assertIs(type(p.__dict__), dict)
        self.assertEqual(p.__dict__, {"x": 1})
        d = {"y": 2}
        p.__dict__ = d
        self.assertIs(p.__dict__, d)
        self.assertIs(vars(p), d)

    def test_replaced_again(self):
        d = self.make()(a=1)
        other = {"z": 26}
        d.__dict__ = other
        self.assertIs(d.__dict__, other)
        self.assertEqual(d.z, 26)
        self.assertEqual(dict(d), {"a": 1})
        d.__dict__ = d
        self.assertIs(d.__dict__, d)
        self.assertEqual(d.a, 1)


class BuiltinAliasTest(unittest.TestCase):
    def build(self, n):
        out = []
        for i in range(n):
            out = [list[int], dict[str, int], tuple[int, ...], set[str],
                   frozenset[bytes], tuple[()], dict[str, list[int]]]
        return out

    def test_shapes(self):
        import types
        for n in (1, 400):
            a_list, a_dict, a_tuple, a_set, a_fset, a_empty, a_nested = self.build(n)
            self.assertIs(a_list.__origin__, list)
            self.assertEqual(a_list.__args__, (int,))
            self.assertEqual(a_dict.__args__, (str, int))
            self.assertEqual(a_tuple.__args__, (int, ...))
            self.assertEqual(a_empty.__args__, ())
            self.assertIs(a_set.__origin__, set)
            self.assertIs(a_fset.__origin__, frozenset)
            self.assertEqual(a_nested.__args__[1], list[int])
            self.assertEqual(repr(a_list), "list[int]")
            self.assertEqual(repr(a_dict), "dict[str, int]")
            self.assertEqual(repr(a_tuple), "tuple[int, ...]")
            self.assertEqual(repr(a_nested), "dict[str, list[int]]")
            self.assertEqual(a_list.__parameters__, ())
            self.assertIsInstance(a_list, types.GenericAlias)
            self.assertEqual(a_list, list[int])
            self.assertNotEqual(a_list, list[str])
            self.assertEqual(hash(a_dict), hash(dict[str, int]))
            self.assertEqual(a_list([1, 2]), [1, 2])
            self.assertEqual(a_dict(a=1), {"a": 1})

    def test_type_variables(self):
        import typing
        T = typing.TypeVar("T")
        K = typing.TypeVar("K")
        for _ in range(300):
            a = list[T]
            b = dict[K, list[T]]
        self.assertEqual(a.__parameters__, (T,))
        self.assertEqual(b.__parameters__, (K, T))
        self.assertEqual(a[int], list[int])
        self.assertEqual(b[str, int], dict[str, list[int]])
        self.assertIs(typing.get_origin(a), list)
        self.assertEqual(typing.get_args(b[str, int]), (str, list[int]))

    def test_subclasses_and_own_hooks(self):
        class L(list):
            pass

        class Own(list):
            def __class_getitem__(cls, item):
                return ("own", cls, item)

        class Meta(type):
            def __getitem__(cls, item):
                return ("meta", item)

        class WithMeta(metaclass=Meta):
            pass

        for _ in range(300):
            a = L[int]
            b = Own[int]
            c = WithMeta[int]
        self.assertIs(a.__origin__, L)
        self.assertEqual(a.__args__, (int,))
        self.assertEqual(b, ("own", Own, int))
        self.assertEqual(c, ("meta", int))

    def test_not_subscriptable(self):
        def sub(cls):
            return cls[int]

        for _ in range(300):
            self.assertEqual(sub(list), list[int])
        for cls in (int, str, float, object):
            with self.assertRaises(TypeError):
                sub(cls)
        self.assertEqual(sub(dict).__args__, (int,))

    def test_cast_and_isinstance_origin(self):
        import typing
        xs = [1, 2]
        for _ in range(300):
            ys = typing.cast(list[int], xs)
        self.assertIs(ys, xs)
        with self.assertRaises(TypeError):
            isinstance(xs, list[int])


class WritelinesTest(unittest.TestCase):
    def test_stringio(self):
        import io
        s = io.StringIO()
        for _ in range(3):
            s.writelines(["ab", "cd\n", ""])
        s.writelines(("x", "y"))
        s.writelines(c for c in "12")
        s.writelines("zw")
        self.assertEqual(s.getvalue(), "abcd\nabcd\nabcd\nxy12zw")

    def test_stringio_overwrite(self):
        import io
        s = io.StringIO("hello world")
        s.seek(0)
        s.writelines(["HE", "L"])
        self.assertEqual(s.getvalue(), "HELlo world")
        self.assertEqual(s.tell(), 3)
        s.seek(0, 2)
        s.writelines(["!", "?"])
        self.assertEqual(s.getvalue(), "HELlo world!?")

    def test_stringio_newline_translation(self):
        import io
        s = io.StringIO(newline="\r\n")
        s.writelines(["a\n", "b\n"])
        self.assertEqual(s.getvalue(), "a\r\nb\r\n")

    def test_bytesio(self):
        import io
        b = io.BytesIO()
        b.writelines([b"ab", bytearray(b"cd"), memoryview(b"ef")])
        b.writelines((b"g",))
        self.assertEqual(b.getvalue(), b"abcdefg")
        b.seek(1)
        b.writelines([b"XY"])
        self.assertEqual(b.getvalue(), b"aXYdefg")

    def test_errors_keep_earlier_lines(self):
        import io
        s = io.StringIO()
        with self.assertRaises(TypeError):
            s.writelines(["ok", 5, "never"])
        self.assertEqual(s.getvalue(), "ok")
        b = io.BytesIO()
        with self.assertRaises(TypeError):
            b.writelines([b"ok", "text"])
        self.assertEqual(b.getvalue(), b"ok")
        s.close()
        with self.assertRaises(ValueError):
            s.writelines(["x"])
        with self.assertRaises(ValueError):
            s.writelines([])

    def test_text_file(self):
        import os
        import tempfile
        fd, path = tempfile.mkstemp()
        os.close(fd)
        try:
            with open(path, "w", encoding="utf-8", newline="\n") as f:
                f.writelines(["first\n", "caf\u00e9\n"])
                f.write("mid\n")
                f.writelines(["last"] * 3)
            with open(path, "rb") as f:
                self.assertEqual(f.read(), "first\ncaf\u00e9\nmid\nlastlastlast".encode("utf-8"))
            with open(path, "wb") as f:
                f.writelines([b"a", b"b"])
                f.write(b"c")
                f.writelines([b"d"] * 2)
            with open(path, "rb") as f:
                self.assertEqual(f.read(), b"abcdd")
        finally:
            os.unlink(path)

    def test_list_grown_by_generator_side_effect(self):
        import io
        lines = ["a", "b"]
        s = io.StringIO()

        def gen():
            for item in lines:
                yield item
                if len(lines) < 4:
                    lines.append("z")

        s.writelines(gen())
        self.assertEqual(s.getvalue(), "abzz")


HOT = 3000


class _Table:
    def __init__(self):
        self.d = {}
        self.log = []

    def __getitem__(self, k):
        return self.d[k]

    def __setitem__(self, k, v):
        self.d[k] = v

    def __contains__(self, k):
        return k in self.d


class _Mapped(collections.abc.MutableMapping):
    def __init__(self):
        self.d = {}

    def __getitem__(self, k):
        return self.d[k]

    def __setitem__(self, k, v):
        self.d[k] = v

    def __delitem__(self, k):
        del self.d[k]

    def __iter__(self):
        return iter(self.d)

    def __len__(self):
        return len(self.d)


class _Counted(dict):
    pass


class ItemLoopsTest(unittest.TestCase):
    """Stores into and membership tests of containers a loop knows nothing of."""

    def test_store_into_instances_in_a_nested_loop(self):
        keys = list(range(20))
        total = 0
        for i in range(HOT // 10):
            m = _Table()
            for j in keys:
                m[j] = j + i
            total += m[19] + len(m.d)
        self.assertEqual(total, sum(19 + i + 20 for i in range(HOT // 10)))

    def test_store_into_a_mapping_subclass(self):
        keys = list(range(20))
        for i in range(HOT // 10):
            m = _Mapped()
            for j in keys:
                m[j] = j * 2
        self.assertEqual(list(m.items())[-1], (19, 38))
        self.assertEqual(len(m), 20)

    def test_membership_of_instances(self):
        m = _Table()
        for j in range(0, 20, 2):
            m[j] = j
        hits = 0
        for i in range(HOT // 10):
            for j in range(20):
                if j in m:
                    hits += 1
        self.assertEqual(hits, 10 * (HOT // 10))

    def test_membership_of_a_mapping_subclass(self):
        m = _Mapped()
        for j in range(0, 20, 2):
            m[j] = j
        hits = misses = 0
        for i in range(HOT // 10):
            for j in range(20):
                if j in m:
                    hits += 1
                if j not in m:
                    misses += 1
        self.assertEqual((hits, misses), (10 * (HOT // 10), 10 * (HOT // 10)))

    def test_membership_of_mixed_containers(self):
        boxes = [{1, 2}, {1: 0}, [1], (1,), "1", _Counted({1: 1}), frozenset([1]), range(2)]
        needles = [1, 1, 1, 1, "1", 1, 1, 1]
        hits = 0
        for i in range(HOT // 4):
            for box, needle in zip(boxes, needles):
                if needle in box:
                    hits += 1
        self.assertEqual(hits, 8 * (HOT // 4))

    def test_store_raises_from_the_loop(self):
        class Fussy:
            def __init__(self):
                self.seen = []

            def __setitem__(self, k, v):
                if k == 7:
                    raise KeyError(k)
                self.seen.append(k)

        m = Fussy()
        with self.assertRaises(KeyError):
            for i in range(HOT):
                for j in (1, 2, 3):
                    m[j] = j
                if i == HOT - 2:
                    m[7] = 0
        self.assertEqual(len(m.seen), 3 * (HOT - 1))

    def test_store_into_something_without_setitem(self):
        with self.assertRaises(TypeError):
            for i in range(HOT):
                target = {} if i < HOT - 1 else 5
                target[i] = i

    def test_mapping_get_through_a_python_getitem(self):
        m = _Mapped()
        for j in range(10):
            m[j] = j * 3
        total = 0
        for i in range(HOT // 10):
            for j in range(12):
                v = m.get(j)
                total += -1 if v is None else v
        self.assertEqual(total, (HOT // 10) * (sum(j * 3 for j in range(10)) - 2))
        self.assertEqual(m.get(99, "dflt"), "dflt")

    def test_getter_method_replaced_after_warming(self):
        class Lookup:
            def __init__(self):
                self.d = {1: "one"}

            def __getitem__(self, k):
                return self.d[k]

            def get(self, k, default=None):
                try:
                    return self[k]
                except KeyError:
                    return default

        m = Lookup()
        got = [m.get(1) for _ in range(HOT)]
        self.assertEqual(set(got), {"one"})
        self.assertIsNone(m.get(2))
        Lookup.get = lambda self, k, default=None: "replaced"
        self.assertEqual([m.get(1) for _ in range(3)], ["replaced"] * 3)
        Lookup.__getitem__ = lambda self, k: "direct"
        del Lookup.get
        with self.assertRaises(AttributeError):
            m.get(1)
        self.assertEqual(m[5], "direct")


class _Shade(enum.Enum):
    RED = 1
    GREEN = 2


class _Level(enum.IntEnum):
    LOW = 1
    MID = 5
    HIGH = 9


class IdentityEqualityTest(unittest.TestCase):
    """== and != of instances whose class keeps object's comparisons."""

    def test_enum_members(self):
        shades = [_Shade.RED, _Shade.GREEN] * 4
        same = sum(1 for _ in range(HOT // 4) for c in shades if c == _Shade.GREEN)
        other = sum(1 for _ in range(HOT // 4) for c in shades if c != _Shade.GREEN)
        self.assertEqual((same, other), (4 * (HOT // 4), 4 * (HOT // 4)))

    def test_plain_instances(self):
        class Node:
            pass

        a, b = Node(), Node()
        results = [(a == a, a == b, a != b, a != a) for _ in range(HOT)]
        self.assertEqual(set(results), {(True, False, True, False)})

    def test_class_with_its_own_eq(self):
        class Money:
            def __init__(self, n):
                self.n = n

            def __eq__(self, other):
                return isinstance(other, Money) and self.n == other.n

        a, b, c = Money(1), Money(1), Money(2)
        results = [(a == b, a != b, a == c, a != c) for _ in range(HOT)]
        self.assertEqual(set(results), {(True, False, False, True)})

    def test_eq_added_after_warming(self):
        class Tag:
            def __init__(self, n):
                self.n = n

        a, b = Tag(1), Tag(1)
        self.assertEqual({a == b for _ in range(HOT)}, {False})
        Tag.__eq__ = lambda self, other: self.n == other.n
        self.assertEqual({a == b for _ in range(5)}, {True})
        self.assertEqual({a != b for _ in range(5)}, {False})

    def test_int_subclass_instances_compare_by_value(self):
        class Count(int):
            pass

        a, b = Count(300), Count(300)
        self.assertEqual({(a == b, a != b) for _ in range(HOT)}, {(True, False)})

    def test_int_enum_arithmetic(self):
        total = 0
        for i in range(HOT):
            total += _Level.MID + i
            total -= _Level.LOW * 2
        self.assertEqual(total, sum(5 + i - 2 for i in range(HOT)))
        self.assertIs(type(_Level.MID + 1), int)
        self.assertEqual(_Level.MID * 2.5, 12.5)
        self.assertEqual(_Level.HIGH // _Level.MID, 1)
        self.assertEqual(_Level.HIGH % _Level.MID, 4)
        self.assertEqual(_Level.MID ** -1, 0.2)
        self.assertEqual(_Level.MID + (1 << 62) + (1 << 62), 5 + (1 << 63))
        self.assertEqual((1 << 63) - 1 + _Level.MID, (1 << 63) + 4)

    def test_int_enum_division_by_zero(self):
        zero = 0
        for op in (lambda: _Level.MID // zero, lambda: _Level.MID % zero, lambda: _Level.MID / zero):
            with self.assertRaises(ZeroDivisionError):
                for _ in range(HOT):
                    op()

    def test_int_enum_ordering(self):
        levels = [_Level.LOW, _Level.MID, _Level.HIGH]
        count = 0
        for _ in range(HOT // 3):
            for lv in levels:
                if lv < _Level.HIGH:
                    count += 1
                if lv >= 5:
                    count += 1
        self.assertEqual(count, 4 * (HOT // 3))


def _plain(a, b=2, *, c=3):
    "the doc"
    return a


@functools.wraps(_plain)
def _wrapped(*args, **kwargs):
    return _plain(*args, **kwargs)


_plain.tag = 5


class FunctionAttributeTest(unittest.TestCase):
    """Reads of a function's attributes from compiled code."""

    def test_names(self):
        for _ in range(HOT):
            name, qual = _plain.__name__, _plain.__qualname__
            doc, module = _plain.__doc__, _plain.__module__
        self.assertEqual((name, qual, doc, module), ("_plain", "_plain", "the doc", __name__))

    def test_local_receiver(self):
        def deco(func):
            return [func.__name__ for _ in range(HOT)][-1], func.__doc__, func.__module__

        self.assertEqual(deco(_plain), ("_plain", "the doc", __name__))
        self.assertEqual(deco(lambda: 0)[0], "<lambda>")
        self.assertIsNone(deco(lambda: 0)[1])

    def test_defaults_code_and_globals(self):
        for _ in range(HOT):
            d, k = _plain.__defaults__, _plain.__kwdefaults__
            co, g = _plain.__code__, _plain.__globals__
        self.assertEqual((d, k), ((2,), {"c": 3}))
        self.assertEqual(co.co_name, "_plain")
        self.assertIs(g, globals())
        self.assertIsNone((lambda: 0).__defaults__)
        self.assertIsNone((lambda: 0).__kwdefaults__)
        self.assertIsNone(_plain.__closure__)

    def test_dict_and_own_attributes(self):
        for _ in range(HOT):
            d, tag, inner = _plain.__dict__, _plain.tag, _wrapped.__wrapped__
        self.assertIs(d, _plain.__dict__)
        self.assertEqual(d["tag"], 5)
        self.assertEqual(tag, 5)
        self.assertIs(inner, _plain)
        self.assertEqual(_wrapped.__name__, "_plain")
        self.assertEqual(_wrapped.__doc__, "the doc")

    def test_reads_follow_stores(self):
        def f():
            pass

        seen = []
        for i in range(HOT):
            if i == HOT - 3:
                f.__name__ = "renamed"
                f.__doc__ = "now documented"
                f.mark = i
            seen.append((f.__name__, f.__doc__, getattr(f, "mark", None)))
        self.assertEqual(seen[0], ("f", None, None))
        self.assertEqual(seen[-1], ("renamed", "now documented", HOT - 3))
        f.__defaults__ = (7,)
        self.assertEqual([f.__defaults__ for _ in range(3)][-1], (7,))
        del f.mark
        with self.assertRaises(AttributeError):
            for _ in range(HOT):
                f.mark

    def test_missing_attribute(self):
        def f():
            pass

        with self.assertRaises(AttributeError) as caught:
            for _ in range(HOT):
                f.nothing_here
        self.assertIn("nothing_here", str(caught.exception))

    def test_class_and_annotations(self):
        def f(x: int) -> str:
            return str(x)

        for _ in range(HOT):
            cls, notes = f.__class__, f.__annotations__
        self.assertIs(cls, type(_plain))
        self.assertEqual(notes, {"x": int, "return": str})
        self.assertIs(f.__annotations__, notes)
        self.assertEqual(f.__type_params__, ())

    def test_attribute_that_is_called(self):
        def f():
            return 1

        f.helper = lambda n: n + 1
        self.assertEqual(sum(f.helper(i) for i in range(HOT)), sum(range(1, HOT + 1)))

    def test_functions_of_many_kinds_at_one_site(self):
        class K:
            def method(self):
                "m doc"

        things = [_plain, _wrapped, K.method, K().method, len, K]
        names = []
        for _ in range(HOT // 6):
            names = [t.__name__ for t in things]
        self.assertEqual(names, ["_plain", "_plain", "method", "method", "len", "K"])

    def test_module_dict(self):
        for _ in range(HOT):
            d = functools.__dict__
        self.assertIs(d, vars(functools))
        self.assertIs(d["wraps"], functools.wraps)
        mod = types.ModuleType("scratch")
        mod.value = 3
        seen = [mod.__dict__ for _ in range(HOT)]
        self.assertIs(seen[0], seen[-1])
        self.assertEqual(seen[0]["value"], 3)
        self.assertEqual(seen[0]["__name__"], "scratch")

    def test_module_subclass_dict(self):
        class Lazy(types.ModuleType):
            def __getattr__(self, name):
                if name == "late":
                    return 42
                raise AttributeError(name)

        mod = Lazy("lazy")
        mod.early = 1
        for _ in range(HOT):
            d, late = mod.__dict__, mod.late
        self.assertEqual(d["early"], 1)
        self.assertEqual(late, 42)
        self.assertNotIn("late", d)


if __name__ == "__main__":
    unittest.main()
