"""`for x in array` and `array.tolist()` read items off the buffer,
`hasattr`/`getattr` on a `SimpleNamespace` answer from its dictionary,
a namespace store on a global runs in compiled code, `list` and `tuple`
subclasses concatenate and repeat as their payloads, a set subclass
built from a set copies its table, and the default reduction of an
instance with `__slots__` is built natively. Each matches the general
path, and overrides stay in charge."""

import array
import copy
import copyreg
import pickle
import types
import unittest

N = 300


class L(list):
    pass


class T(tuple):
    pass


class S(set):
    pass


class LoudAdd(list):
    def __add__(self, other):
        return "added"

    def __mul__(self, n):
        return "times"

    def __rmul__(self, n):
        return "rtimes"


class RightAdd(list):
    def __radd__(self, other):
        return "right"


class LoudIter(set):
    def __iter__(self):
        return iter([99])


class Odd:
    def __init__(self, v):
        self.v = v

    def __hash__(self):
        return 1

    def __eq__(self, other):
        return isinstance(other, Odd) and self.v == other.v


CFG = types.SimpleNamespace(a=1)


class ArrayLoops(unittest.TestCase):
    def test_for_loop_matches_indexing(self):
        for code in "bBhHiIlLqQfd":
            a = array.array(code, range(20))
            for _ in range(N):
                got = []
                for x in a:
                    got.append(x)
            self.assertEqual(got, [a[i] for i in range(len(a))])
            self.assertEqual({type(x) for x in got}, {type(a[0])})

    def test_empty_and_unicode(self):
        for _ in range(N):
            for x in array.array("i"):
                self.fail("no items")
        u = array.array("w", "héllo")
        for _ in range(N):
            got = [c for c in u]
        self.assertEqual(got, list("héllo"))
        self.assertEqual(u.tolist(), list("héllo"))

    def test_items_appended_during_the_loop_are_reached(self):
        for _ in range(N):
            a = array.array("i", [1, 2, 3])
            seen = []
            for x in a:
                seen.append(x)
                if len(a) < 6:
                    a.append(x * 10)
        self.assertEqual(seen, [1, 2, 3, 10, 20, 30])

    def test_items_removed_during_the_loop(self):
        for _ in range(N):
            a = array.array("i", range(10))
            seen = []
            for x in a:
                seen.append(x)
                if x == 3:
                    del a[5:]
        self.assertEqual(seen, [0, 1, 2, 3, 4])

    def test_shared_iterator_stays_exhausted(self):
        for _ in range(N):
            a = array.array("d", [1.5, 2.5])
            it = iter(a)
            total = 0.0
            for x in it:
                total += x
            a.append(9.0)
            self.assertEqual(list(it), [])
        self.assertEqual(total, 4.0)

    def test_big_unsigned_items(self):
        a = array.array("Q", [1, 2**64 - 1, 3])
        for _ in range(N):
            got = [x for x in a]
        self.assertEqual(got, [1, 2**64 - 1, 3])
        self.assertEqual(a.tolist(), [1, 2**64 - 1, 3])

    def test_break_and_nested(self):
        a = array.array("h", range(8))
        for _ in range(N):
            pairs = 0
            for x in a:
                if x == 5:
                    break
                for y in a:
                    pairs += x < y
        self.assertEqual(pairs, 7 + 6 + 5 + 4 + 3)

    def test_subclass_iter_override(self):
        class Twice(array.array):
            def __iter__(self):
                for i in range(len(self)):
                    yield self[i] * 2

        a = Twice("i", [1, 2, 3])
        for _ in range(N):
            got = [x for x in a]
        self.assertEqual(got, [2, 4, 6])

    def test_tolist(self):
        for code in "bBhHiIlLqQfd":
            a = array.array(code, range(12))
            for _ in range(N):
                got = a.tolist()
            self.assertIs(type(got), list)
            self.assertEqual(got, [a[i] for i in range(12)])
        self.assertEqual(array.array("i").tolist(), [])
        with self.assertRaises(TypeError):
            array.array("i").tolist(1)

    def test_iterator_type_and_pickle_state(self):
        a = array.array("i", [4, 5, 6])
        it = iter(a)
        next(it)
        fn, args, state = it.__reduce__()
        self.assertIs(fn, iter)
        self.assertEqual(state, 1)
        loop_types = set()
        for _ in range(N):
            for x in a:
                loop_types.add(type(x))
        self.assertEqual(loop_types, {int})


class NamespaceProbes(unittest.TestCase):
    def test_hasattr(self):
        ns = types.SimpleNamespace(a=1, _p=2)
        hits = misses = 0
        for _ in range(N):
            hits += hasattr(ns, "a") + hasattr(ns, "_p")
            misses += hasattr(ns, "z") + hasattr(ns, "_q")
        self.assertEqual((hits, misses), (2 * N, 0))
        for _ in range(N):
            self.assertTrue(hasattr(ns, "__dict__"))
            self.assertTrue(hasattr(ns, "__eq__"))
            self.assertTrue(hasattr(ns, "__replace__"))

    def test_getattr_default(self):
        ns = types.SimpleNamespace(a=1)
        for _ in range(N):
            self.assertEqual(getattr(ns, "a", None), 1)
            self.assertIsNone(getattr(ns, "z", None))
            self.assertEqual(getattr(ns, "zz", 7), 7)
        with self.assertRaises(AttributeError):
            getattr(ns, "z")

    def test_added_and_removed_names(self):
        ns = types.SimpleNamespace()
        for i in range(N):
            self.assertFalse(hasattr(ns, "k"))
            ns.k = i
            self.assertTrue(hasattr(ns, "k"))
            del ns.k

    def test_generic_alias_reads_through_its_origin(self):
        alias = list[int]
        for _ in range(N):
            self.assertTrue(hasattr(alias, "append"))
            self.assertFalse(hasattr(alias, "no_such_name"))
            self.assertIsNone(getattr(int | str, "no_such_name", None))

    def test_store_on_a_global(self):
        for i in range(N):
            CFG.b = i
            CFG.c = [i]
        self.assertEqual((CFG.a, CFG.b, CFG.c), (1, N - 1, [N - 1]))
        self.assertEqual(vars(CFG), {"a": 1, "b": N - 1, "c": [N - 1]})

    def test_store_on_an_attribute_value(self):
        class Holder:
            pass

        h = Holder()
        h.ns = types.SimpleNamespace()
        for i in range(N):
            h.ns.count = i
            h.ns.label = "x%d" % i
        self.assertEqual((h.ns.count, h.ns.label), (N - 1, "x%d" % (N - 1)))

    def test_store_releases_the_old_value(self):
        import weakref

        class Node:
            pass

        ns = types.SimpleNamespace()
        refs = []
        for _ in range(50):
            n = Node()
            refs.append(weakref.ref(n))
            CFG.node = n
            ns.node = n
        del n
        import gc

        gc.collect()
        self.assertEqual(sum(r() is not None for r in refs), 1)
        del CFG.node


class SubclassArithmetic(unittest.TestCase):
    def test_list_subclass(self):
        a, b = L([1, 2]), L([3])
        for _ in range(N):
            r1, r2, r3, r4, r5, r6 = a + b, a + [9], [9] + a, a * 2, 2 * a, a * 0
        self.assertEqual((r1, r2, r3), ([1, 2, 3], [1, 2, 9], [9, 1, 2]))
        self.assertEqual((r4, r5, r6), ([1, 2, 1, 2], [1, 2, 1, 2], []))
        for r in (r1, r2, r3, r4, r5, r6):
            self.assertIs(type(r), list)
        self.assertEqual((a, b), ([1, 2], [3]))
        self.assertIsNot(a + L(), a)

    def test_tuple_subclass(self):
        a, b = T((1, 2)), T((3,))
        for _ in range(N):
            r1, r2, r3, r4, r5 = a + b, a + (9,), (9,) + a, a * 2, 2 * a
        self.assertEqual((r1, r2, r3), ((1, 2, 3), (1, 2, 9), (9, 1, 2)))
        self.assertEqual((r4, r5), ((1, 2, 1, 2), (1, 2, 1, 2)))
        for r in (r1, r2, r3, r4, r5):
            self.assertIs(type(r), tuple)

    def test_mixed_kinds_raise(self):
        a, t = L([1]), T((1,))
        for bad in (
            lambda: a + t,
            lambda: t + a,
            lambda: a + (1,),
            lambda: t + [1],
            lambda: a * 1.5,
            lambda: a * a,
            lambda: a + 1,
            lambda: 1 + t,
        ):
            for _ in range(5):
                with self.assertRaises(TypeError):
                    bad()

    def test_overrides_stay_in_charge(self):
        x, plain = LoudAdd([1]), L([2])
        for _ in range(N):
            got = (x + plain, x * 2, 2 * x, plain + RightAdd([3]), [0] + RightAdd([3]))
        self.assertEqual(got, ("added", "times", "rtimes", "right", "right"))
        self.assertEqual(plain + x, [2, 1])

    def test_negative_and_bool_counts(self):
        a = L([1, 2])
        for _ in range(N):
            got = (a * -1, a * True, False * a)
        self.assertEqual(got, ([], [1, 2], []))

    def test_class_change_is_seen(self):
        class M(list):
            pass

        m = M([1])
        for _ in range(N):
            self.assertEqual(m + m, [1, 1])
        M.__add__ = lambda self, other: "late"
        for _ in range(N):
            self.assertEqual(m + m, "late")

    def test_namedtuple_concatenates_as_a_tuple(self):
        from collections import namedtuple

        P = namedtuple("P", "x y")
        p = P(1, 2)
        for _ in range(N):
            r = p + p
        self.assertEqual(r, (1, 2, 1, 2))
        self.assertIs(type(r), tuple)


class SetSubclassCopies(unittest.TestCase):
    def test_copy_from_sets(self):
        base = set(range(20))
        s = S(base)
        for _ in range(N):
            a, b = S(s), S(base)
        self.assertEqual((a, b), (base, base))
        self.assertIs(type(a), S)
        a.add(99)
        b.discard(0)
        self.assertEqual((len(s), len(base)), (20, 20))
        self.assertNotIn(99, s)

    def test_reinit(self):
        s = S([1, 2])
        for _ in range(N):
            s.__init__({3, 4})
        self.assertEqual(s, {3, 4})
        s.__init__(s)
        self.assertIn(len(s), (0, 2))
        s.__init__()
        self.assertEqual(s, set())

    def test_a_set_source_is_read_off_its_table(self):
        # (As CPython's `set_update_internal` reads any set: an
        # overridden `__iter__` isn't asked.)
        loud = LoudIter([1, 2, 3])
        for _ in range(N):
            got = S(loud)
        self.assertEqual(got, {1, 2, 3})
        self.assertEqual(list(loud), [99])

    def test_colliding_elements_survive(self):
        src = {Odd(i) for i in range(6)}
        for _ in range(20):
            got = S(src)
        self.assertEqual(len(got), 6)
        self.assertIn(Odd(3), got)
        self.assertNotIn(Odd(9), got)

    def test_frozenset_and_other_sources(self):
        for _ in range(N):
            got = (S(frozenset({1, 2})), S([1, 1, 2]), S("ab"), S({1: 2}))
        self.assertEqual(got, ({1, 2}, {1, 2}, {"a", "b"}, {1}))


class Slotted:
    __slots__ = ("x", "y")

    def __init__(self, x, y):
        self.x = x
        self.y = y


class SlottedChild(Slotted):
    pass


class Private:
    __slots__ = ("__p", "q", "__weakref__")

    def __init__(self):
        self.__p = 1
        self.q = 2

    def p(self):
        return self.__p


class Empty:
    __slots__ = ()


class OwnState:
    __slots__ = ("a",)

    def __init__(self, a):
        self.a = a

    def __getstate__(self):
        return {"a": self.a * 10}

    def __setstate__(self, state):
        self.a = state["a"]


class NewArgs:
    __slots__ = ("a",)

    def __new__(cls, a=0):
        self = object.__new__(cls)
        self.a = a
        return self

    def __getnewargs__(self):
        return (self.a + 1,)


class SlottedCopies(unittest.TestCase):
    def test_reduce_shape(self):
        s = Slotted(1, [2])
        for _ in range(N):
            r = s.__reduce_ex__(4)
        self.assertEqual(r, (copyreg.__newobj__, (Slotted,), (None, {"x": 1, "y": [2]}), None, None))
        self.assertIs(r[2][1]["y"], s.y)
        self.assertEqual(list(r[2][1]), ["x", "y"])
        self.assertEqual(Slotted.__slotnames__, ["x", "y"])

    def test_copy_and_deepcopy(self):
        s = Slotted(1, [2])
        for _ in range(N):
            c, d = copy.copy(s), copy.deepcopy(s)
        self.assertIs(type(c), Slotted)
        self.assertEqual((c.x, d.x, d.y), (1, 1, [2]))
        self.assertIs(c.y, s.y)
        self.assertIsNot(d.y, s.y)

    def test_unset_slot_stays_unset(self):
        s = Slotted(1, 2)
        del s.y
        for _ in range(N):
            r = s.__reduce_ex__(4)
            c = copy.copy(s)
        self.assertEqual(r[2], (None, {"x": 1}))
        self.assertFalse(hasattr(c, "y"))
        del s.x
        self.assertIsNone(s.__reduce_ex__(4)[2])

    def test_values_are_read_each_time(self):
        s = Slotted(0, 0)
        for i in range(N):
            s.x = i
            self.assertEqual(s.__reduce_ex__(4)[2][1]["x"], i)

    def test_dict_and_slots(self):
        s = SlottedChild(1, 2)
        for _ in range(N):
            r0 = s.__reduce_ex__(4)
        self.assertEqual(r0[2], (None, {"x": 1, "y": 2}))
        s.z = 3
        for _ in range(N):
            r1 = s.__reduce_ex__(4)
            c = copy.copy(s)
        self.assertEqual(r1[2], ({"z": 3}, {"x": 1, "y": 2}))
        self.assertEqual((c.x, c.y, c.z), (1, 2, 3))
        self.assertIsNot(c.__dict__, s.__dict__)

    def test_private_names_and_weakref_slot(self):
        s = Private()
        for _ in range(N):
            r = s.__reduce_ex__(4)
            c = copy.copy(s)
        self.assertEqual(r[2], (None, {"_Private__p": 1, "q": 2}))
        self.assertEqual((c.p(), c.q), (1, 2))

    def test_empty_slots(self):
        e = Empty()
        for _ in range(N):
            r = e.__reduce_ex__(4)
        self.assertEqual(r, (copyreg.__newobj__, (Empty,), None, None, None))
        self.assertIs(type(copy.copy(e)), Empty)

    def test_own_getstate_and_getnewargs(self):
        o, n = OwnState(2), NewArgs(5)
        for _ in range(N):
            ro, rn = o.__reduce_ex__(4), n.__reduce_ex__(4)
        self.assertEqual(ro[2], {"a": 20})
        self.assertEqual(copy.copy(o).a, 20)
        self.assertEqual(rn[1], (NewArgs, 6))
        self.assertEqual(copy.copy(n).a, 5)

    def test_getstate_added_later(self):
        class Late:
            __slots__ = ("v",)

        obj = Late()
        obj.v = 1
        for _ in range(N):
            self.assertEqual(obj.__reduce_ex__(4)[2], (None, {"v": 1}))
        Late.__getstate__ = lambda self: "custom"
        for _ in range(N):
            self.assertEqual(obj.__reduce_ex__(4)[2], "custom")

    def test_pickle_round_trip(self):
        s = SlottedChild("a", (1, 2))
        s.extra = [3]
        for proto in range(2, pickle.HIGHEST_PROTOCOL + 1):
            for _ in range(20):
                t = pickle.loads(pickle.dumps(s, proto))
            self.assertEqual((t.x, t.y, t.extra), ("a", (1, 2), [3]))


if __name__ == "__main__":
    unittest.main()
