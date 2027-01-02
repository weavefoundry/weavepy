"""Descriptor and enum reads inside expressions, and enum members as keys.

A read through a Python descriptor or an enum member's `name` / `value`
whose result feeds an expression (`t += s.value`, `(i, s.value)`,
`xs[s.value]`) is served from a memo the compiled site keeps for the
receiver's class. Each case runs hot and changes something the memo
depends on partway through: the descriptor on the class, the
descriptor's `__get__`, that function's code, the member's value, or
the instance's own attributes. The key cases look up enum members and
tuples holding them in dicts and sets, where equality must stay exact
for int-like members, members with their own `__eq__`, and foreign keys
of the same hash.
"""

import enum
import unittest

N = 3000


class State(enum.Enum):
    IDLE = 0
    RUN = 1
    DONE = 2


class Color(enum.Enum):
    RED = 10
    BLUE = 20


class Level(enum.IntEnum):
    LOW = 1
    HIGH = 2


class Word(enum.StrEnum):
    YES = "yes"
    NO = "no"


class Scaled(enum.Enum):
    A = 1
    B = 2

    @property
    def value(self):
        return self._value_ * 10


class ByValue(enum.Enum):
    ONE = 1
    TWO = 2

    def __eq__(self, other):
        if isinstance(other, ByValue):
            return self is other
        return self._value_ == other

    def __hash__(self):
        return hash(self._value_)


class Plain:
    def __init__(self, value):
        self.value = value
        self.name = "plain"


class Get:
    def __init__(self, k):
        self.k = k

    def __get__(self, inst, owner=None):
        if inst is None:
            return self
        return inst.base + self.k


class GetSet(Get):
    def __set__(self, inst, value):
        inst.base = value - self.k


class Owner:
    def __get__(self, inst, owner=None):
        return owner.__name__ if inst is not None else self


class Raises:
    def __get__(self, inst, owner=None):
        if inst is None:
            return self
        if inst.base % 7 == 0:
            raise AttributeError("no")
        return inst.base


def other_get(self, inst, owner=None):
    return -1 if inst is not None else self


def code_donor(self, inst, owner=None):
    return -2 if inst is not None else self


class EnumReads(unittest.TestCase):
    def test_value_in_arithmetic(self):
        s, t = State.RUN, 0
        for i in range(N):
            t += s.value
        self.assertEqual(t, N)

    def test_value_in_each_context(self):
        s, xs = State.DONE, [5, 6, 7]
        t, pairs, hits = 0, [], 0
        for i in range(N):
            t += xs[s.value]
            pairs.append((i, s.value, s.name))
            if s.value == 2:
                hits += 1
            t += max(s.value, 1) + s.value * 2 - len(s.name)
        self.assertEqual(t, N * (7 + 2 + 4 - 4))
        self.assertEqual(hits, N)
        self.assertEqual(pairs[0], (0, 2, "DONE"))
        self.assertEqual(pairs[-1], (N - 1, 2, "DONE"))

    def test_members_of_several_classes_at_one_site(self):
        things = [State.RUN, Color.BLUE, Plain(5), Level.HIGH, Word.NO, Scaled.B]
        t, names = 0, []
        for i in range(N):
            x = things[i % len(things)]
            v = x.value
            t += v if isinstance(v, int) else len(v)
            if i < len(things):
                names.append(x.name)
        self.assertEqual(t, (N // 6) * (1 + 20 + 5 + 2 + 2 + 20))
        self.assertEqual(names, ["RUN", "BLUE", "plain", "HIGH", "NO", "B"])

    def test_own_value_property(self):
        s, t = Scaled.A, 0
        for i in range(N):
            t += s.value
        self.assertEqual(t, 10 * N)

    def test_value_reassigned_on_the_member(self):
        class E(enum.Enum):
            A = 1

        s, t = E.A, 0
        for i in range(N):
            if i == N // 2:
                s._value_ = 5
            t += s.value
        self.assertEqual(t, N // 2 + 5 * (N - N // 2))

    def test_value_replaced_on_the_class(self):
        class E(enum.Enum):
            A = 1

        s, t = E.A, 0
        for i in range(N):
            if i == N // 3:
                E.value = property(lambda self: 100)
            elif i == 2 * (N // 3):
                del E.value
            t += s.value
        third = N // 3
        self.assertEqual(t, third + 100 * third + (N - 2 * third))

    def test_name_of_a_temporary(self):
        t = 0
        for i in range(N):
            t += len(State(i % 3).name) + State(i % 3).value
        self.assertEqual(t, sum(len(State(i % 3).name) + i % 3 for i in range(N)))


class DescriptorReads(unittest.TestCase):
    def cls(self, descr):
        class P:
            d = descr

            def __init__(self, base):
                self.base = base

        return P

    def test_non_data_in_arithmetic(self):
        o, t = self.cls(Get(3))(4), 0
        for i in range(N):
            t += o.d
        self.assertEqual(t, 7 * N)

    def test_data_in_each_context(self):
        o, xs = self.cls(GetSet(1))(1), [5, 6, 7]
        t, pairs = 0, []
        for i in range(N):
            t += xs[o.d] + max(o.d, 0)
            pairs.append((i, o.d))
            if o.d == 2:
                t += 1
        self.assertEqual(t, N * (7 + 2 + 1))
        self.assertEqual(pairs[-1], (N - 1, 2))

    def test_instance_shadows_a_non_data_descriptor(self):
        o, t = self.cls(Get(3))(4), 0
        for i in range(N):
            if i == N // 3:
                o.__dict__["d"] = 100
            elif i == 2 * (N // 3):
                del o.__dict__["d"]
            t += o.d
        third = N // 3
        self.assertEqual(t, 7 * third + 100 * third + 7 * (N - 2 * third))

    def test_instance_cannot_shadow_a_data_descriptor(self):
        o, t = self.cls(GetSet(3))(4), 0
        o.__dict__["d"] = 100
        for i in range(N):
            t += o.d
        self.assertEqual(t, 7 * N)

    def test_descriptor_replaced_on_the_class(self):
        P = self.cls(Get(3))
        o, t = P(4), 0
        for i in range(N):
            if i == N // 2:
                P.d = Get(10)
            t += o.d
        self.assertEqual(t, 7 * (N // 2) + 14 * (N - N // 2))

    def test_descriptor_replaced_by_a_plain_value(self):
        P = self.cls(Get(3))
        o, t = P(4), 0
        for i in range(N):
            if i == N // 2:
                P.d = 1
            t += o.d
        self.assertEqual(t, 7 * (N // 2) + (N - N // 2))

    def test_get_replaced_on_the_descriptor_class(self):
        class D(Get):
            def __get__(self, inst, owner=None):
                return 1 if inst is not None else self

        o, t = self.cls(D(0))(4), 0
        for i in range(N):
            if i == N // 3:
                D.__get__ = other_get
            elif i == 2 * (N // 3):
                del D.__get__
            t += o.d
        third = N // 3
        self.assertEqual(t, third - third + 4 * (N - 2 * third))

    def test_code_of_get_replaced(self):
        class D:
            def __get__(self, inst, owner=None):
                return 1 if inst is not None else self

        o, t = self.cls(D())(4), 0
        for i in range(N):
            if i == N // 2:
                D.__get__.__code__ = code_donor.__code__
            t += o.d
        self.assertEqual(t, N // 2 - 2 * (N - N // 2))

    def test_owner_of_each_class(self):
        class A:
            d = Owner()

        class B(A):
            pass

        class C(A):
            d = Owner()

        things, seen = [A(), B(), C()], []
        for i in range(N):
            seen.append(things[i % 3].d + str(i % 2))
        self.assertEqual(seen[:3], ["A0", "B1", "C0"])
        self.assertEqual(len(set(seen)), 6)

    def test_temporary_receiver(self):
        P, t = self.cls(Get(3)), 0
        for i in range(N):
            t += P(i).d
        self.assertEqual(t, sum(range(N)) + 3 * N)

    def test_get_that_raises(self):
        P = self.cls(Raises())
        t, missed = 0, 0
        for i in range(N):
            o = P(i)
            try:
                t += o.d
            except AttributeError:
                missed += 1
        self.assertEqual(missed, len(range(0, N, 7)))
        self.assertEqual(t, sum(i for i in range(N) if i % 7))

    def test_getattr_hook_added_later(self):
        P = self.cls(Raises())
        t = 0
        for i in range(N):
            if i == N // 2:
                P.__getattr__ = lambda self, name: 1000
            o = P(i + 1)
            try:
                t += o.d
            except AttributeError:
                t -= 1
        want = 0
        for i in range(N):
            b = i + 1
            want += b if b % 7 else (-1 if i < N // 2 else 1000)
        self.assertEqual(t, want)

    def test_read_on_the_class(self):
        d = Get(3)
        P = self.cls(d)
        o, same = P(1), 0
        for i in range(N):
            same += (P.d is d) + o.d
        self.assertEqual(same, N * 5)


class PropertyLoops(unittest.TestCase):
    def test_accumulating_properties(self):
        def helper(x):
            return x + 1

        class P:
            def __init__(self):
                self.x, self.items = 3, [1, 2, 3]

            @property
            def leaf(self):
                return self.x

            @property
            def calls(self):
                return helper(self.x)

            @property
            def size(self):
                return len(self.items)

        o, a, b, c = P(), 0, 0, 0
        for i in range(N):
            a += o.leaf
        for i in range(N):
            b += o.calls
        for i in range(N):
            if i == N // 2:
                o.items.append(4)
            c += o.size
        self.assertEqual((a, b), (3 * N, 4 * N))
        self.assertEqual(c, 3 * (N // 2) + 4 * (N - N // 2))

    def test_property_replaced_in_the_loop(self):
        class P:
            x = 3

            @property
            def v(self):
                return self.x

        o, t = P(), 0
        for i in range(N):
            if i == N // 2:
                P.v = property(lambda self: 10)
            t += o.v
        self.assertEqual(t, 3 * (N // 2) + 10 * (N - N // 2))

    def test_property_that_raises_in_the_loop(self):
        class P:
            n = 0

            @property
            def v(self):
                P.n += 1
                if P.n % 5 == 0:
                    raise ValueError(P.n)
                return 1

        o, t, bad = P(), 0, 0
        for i in range(N):
            try:
                t += o.v
            except ValueError:
                bad += 1
        self.assertEqual((t, bad), (N - N // 5, N // 5))


class EnumKeys(unittest.TestCase):
    def test_members_as_keys(self):
        by = {State.IDLE: "i", State.RUN: "r"}
        got = []
        for i in range(N):
            s = State(i % 3)
            got.append((by.get(s), by.get(s, "?"), s in by))
        self.assertEqual(got[:3], [("i", "i", True), ("r", "r", True), (None, "?", False)])
        self.assertEqual(len(set(got)), 3)
        t = 0
        for i in range(N):
            t += len(by[State(i % 2)])
        self.assertEqual(t, N)
        with self.assertRaises(KeyError) as cm:
            for i in range(N):
                by[State(i % 3)]
        self.assertIs(cm.exception.args[0], State.DONE)

    def test_pairs_of_members_as_keys(self):
        table = {
            (State.IDLE, "go"): State.RUN,
            (State.RUN, "go"): State.DONE,
            (State.RUN, "stop"): State.IDLE,
        }
        events = ["go", "stop", "wait"]
        s, path, known = State.IDLE, [], 0
        for i in range(N):
            ev = events[i % 3]
            if (s, ev) in table:
                known += 1
            nxt = table.get((s, ev))
            if nxt is None:
                nxt = table.get((s, ev), State.IDLE)
            else:
                self.assertIs(table[s, ev], nxt)
            s = nxt
            if i < 6:
                path.append(s.name)
        self.assertEqual(path, ["RUN", "IDLE", "IDLE", "RUN", "IDLE", "IDLE"])
        self.assertEqual(known, 2 * (N // 3))
        with self.assertRaises(KeyError) as cm:
            for i in range(N):
                table[State(i % 3), "go"]
        self.assertEqual(cm.exception.args[0], (State.DONE, "go"))

    def test_sets_of_pairs(self):
        seen = {(State.RUN, 1), (Color.RED, "x"), (State.IDLE, None)}
        hits = 0
        for i in range(N):
            hits += (State(i % 3), 1) in seen
            hits += (Color.RED, "x") in seen
            hits += (State.IDLE, None) in seen
            hits += (Color.BLUE, "x") in seen
        self.assertEqual(hits, N // 3 + 2 * N)

    def test_int_like_members_equal_plain_ints(self):
        by_int = {(1, "a"): "one", (2, "a"): "two"}
        by_member = {(Level.LOW, "a"): "low", (Level.HIGH, "a"): "high"}
        got = []
        for i in range(N):
            m = Level(1 + i % 2)
            got.append((by_int.get((m, "a")), by_int[m, "a"], (m, "a") in by_int))
            got.append((by_member.get((int(m), "a")), by_member[int(m), "a"]))
        self.assertEqual(got[:2], [("one", "one", True), ("low", "low")])
        self.assertEqual(got[2:4], [("two", "two", True), ("high", "high")])
        self.assertEqual(len(set(map(str, got))), 4)

    def test_str_members_equal_plain_strs(self):
        by_str = {("yes", 1): "y", ("no", 1): "n"}
        got = set()
        for i in range(N):
            w = Word.YES if i % 2 else Word.NO
            got.add((by_str.get((w, 1)), by_str[w, 1], (w, 1) in by_str, (w, 2) in by_str))
        self.assertEqual(got, {("y", "y", True, False), ("n", "n", True, False)})

    def test_members_with_their_own_equality(self):
        by_int = {(1, "a"): "one", 2: "two"}
        by_member = {(ByValue.ONE, "a"): "m1", ByValue.TWO: "m2"}
        got = set()
        for i in range(N):
            got.add((
                by_int.get((ByValue.ONE, "a")),
                by_int[ByValue.ONE, "a"],
                (ByValue.ONE, "a") in by_int,
                by_int.get(ByValue.TWO),
                by_member.get((1, "a")),
                by_member[2],
                (ByValue.TWO, "a") in by_member,
            ))
        self.assertEqual(got, {("one", "one", True, "two", "m1", "m2", False)})

    def test_foreign_key_of_the_same_hash(self):
        calls = []

        class Twin:
            def __init__(self, like):
                self.like = like

            def __hash__(self):
                return hash(self.like)

            def __eq__(self, other):
                calls.append(1)
                return other == self.like or other is self

        key = (State.RUN, "go")
        d = {Twin(key): "twin", Twin(State.DONE): "member"}
        got = set()
        for i in range(N):
            got.add((d.get((State.RUN, "go")), d[State.RUN, "go"], (State.RUN, "go") in d))
            got.add((d.get(State.DONE), d[State.DONE], State.DONE in d))
            got.add((d.get((State.IDLE, "go")), (State.IDLE, "go") in d))
        self.assertEqual(got, {("twin", "twin", True), ("member", "member", True), (None, False)})
        self.assertEqual(len(calls), 6 * N)

    def test_unhashable_item_in_the_pair(self):
        d = {(State.RUN, 1): 1}
        for i in range(N // 10):
            with self.assertRaises(TypeError):
                d.get((State.RUN, []))
            with self.assertRaises(TypeError):
                (State.RUN, []) in d
            with self.assertRaises(TypeError):
                d[State.RUN, []]


class MemberEquality(unittest.TestCase):
    def test_equal_and_unequal(self):
        s, eq, ne = State.RUN, 0, 0
        for i in range(N):
            o = State(i % 3)
            eq += s == o
            ne += s != o
        self.assertEqual((eq, ne), (N // 3, N - N // 3))

    def test_match_over_members(self):
        counts = [0, 0, 0, 0]
        for i in range(N):
            s = State(i % 3) if i % 4 else Color.RED
            match s:
                case State.IDLE:
                    counts[0] += 1
                case State.RUN:
                    counts[1] += 1
                case State.DONE:
                    counts[2] += 1
                case _:
                    counts[3] += 1
        want = [0, 0, 0, 0]
        for i in range(N):
            want[i % 3 if i % 4 else 3] += 1
        self.assertEqual(counts, want)

    def test_other_operand_decides(self):
        class Always:
            def __eq__(self, other):
                return True

            def __ne__(self, other):
                return False

        class Sub(Plain):
            pass

        s, a, t = State.RUN, Always(), 0
        p, q = Plain(1), Sub(1)
        for i in range(N):
            t += (s == a) + (a == s) + (s != a) + (p == q) + (p != q) + (p == p)
            t += (ByValue.ONE == 1) + (1 == ByValue.ONE) + (ByValue.ONE == ByValue.TWO)
        self.assertEqual(t, N * (2 + 0 + 0 + 1 + 1 + 2))


if __name__ == "__main__":
    unittest.main()
