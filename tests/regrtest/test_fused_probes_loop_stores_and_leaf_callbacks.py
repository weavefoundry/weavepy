"""Fused sites and callback lanes in hot code: loop variables stored
straight from a list's, tuple's or range's step (heap items, a variable
holding its value's last reference, variables shared with closures, lists
changed while they are walked); one-argument builtin calls on a local;
hasattr and getattr with a constant name answered from a memo kept at the
site (instance values, class values, methods, properties, slots, hooks,
classes that change under the site); loops over a string's characters;
membership scans of lists; loops over opaque iterators; calls of
functools.partial objects, their __call__ read as a method; callbacks
that return an argument or a constant; predicates given to filter; and
the int operations a compiled callback runs in line."""

import gc
import unittest
import weakref

HOT = 3000


class Node:
    __slots__ = ("v", "__weakref__")

    def __init__(self, v):
        self.v = v


class Loud:
    log = []

    def __init__(self, v):
        self.v = v

    def __del__(self):
        Loud.log.append(self.v)


class LoopStoreTest(unittest.TestCase):
    def test_heap_items(self):
        words = [str(i) for i in range(20)]

        def run():
            n = 0
            last = None
            for w in words:
                n += len(w)
                last = w
            return n, last

        for _ in range(HOT):
            self.assertEqual(run(), (30, "19"))

    def test_int_items(self):
        nums = list(range(100, 120))

        def run():
            t = 0
            for v in nums:
                t += v
            return t, v

        for _ in range(HOT):
            self.assertEqual(run(), (2190, 119))

    def test_mixed_items(self):
        items = [1, "a", 2.5, None, (1, 2), [3], True, {"k": 1}, 10 ** 30, b"x"] * 2

        def run():
            out = []
            for v in items:
                out.append(type(v).__name__)
            return out, v

        want = ["int", "str", "float", "NoneType", "tuple", "list", "bool", "dict", "int",
                "bytes"] * 2
        for _ in range(HOT):
            got, v = run()
            self.assertEqual(got, want)
            self.assertEqual(v, b"x")

    def test_tuple_and_range(self):
        pairs = tuple((i, str(i)) for i in range(10))

        def run(n):
            t = 0
            for p in pairs:
                t += p[0]
            for i in range(n):
                t += i
            for i in range(n, 0, -1):
                t += i
            return t, p, i

        for _ in range(HOT):
            self.assertEqual(run(10), (45 + 45 + 55, (9, "9"), 1))

    def test_variable_holds_last_reference(self):
        # The list gives each item up before the next step: the store
        # releases the previous one, whose finalizer runs then.
        def run():
            Loud.log.clear()
            items = [Loud(i) for i in range(6)]
            seen = []
            k = 0
            for x in items:
                items[k] = None
                k += 1
                seen.append((x.v, list(Loud.log)))
            del x
            return seen, list(Loud.log)

        want_seen = [(i, list(range(i))) for i in range(6)]
        for _ in range(HOT // 10):
            seen, log = run()
            self.assertEqual(seen, want_seen)
            self.assertEqual(log, list(range(6)))

    def test_weak_items_die_at_the_store(self):
        def run():
            items = [Node(i) for i in range(5)]
            refs = [weakref.ref(n) for n in items]
            alive = []
            k = 0
            for n in items:
                items[k] = None
                k += 1
                alive.append(sum(r() is not None for r in refs))
            return alive

        for _ in range(HOT // 10):
            self.assertEqual(run(), [5, 4, 3, 2, 1])

    def test_variable_starts_as_other_values(self):
        words = ["a", "b", "c"]

        def run(start):
            x = start
            for x in words:
                pass
            return x

        for k in range(HOT):
            self.assertEqual(run(k), "c")
            self.assertEqual(run([k]), "c")
            self.assertEqual(run("z"), "c")
            self.assertEqual(run(None), "c")
            self.assertEqual(run(2.5), "c")

    def test_empty_loop_keeps_variable(self):
        def run(xs, start):
            x = start
            for x in xs:
                pass
            return x

        for _ in range(HOT):
            self.assertEqual(run([], "kept"), "kept")
            self.assertEqual(run((), 7), 7)
            self.assertEqual(run(range(0), None), None)
            self.assertEqual(run(["new"], "kept"), "new")

    def test_deleted_variable(self):
        words = ["a", "b", "c"]

        def run():
            out = []
            for w in words:
                out.append(w)
                del w
            return out

        def unbound():
            for w in words:
                del w
            return w

        for _ in range(HOT):
            self.assertEqual(run(), ["a", "b", "c"])
        for _ in range(50):
            with self.assertRaises(UnboundLocalError):
                unbound()

    def test_closure_variable(self):
        words = ["a", "b", "c"]

        def run():
            fs = []
            for w in words:
                fs.append(lambda: w)
            return [f() for f in fs], w

        for _ in range(HOT):
            self.assertEqual(run(), (["c", "c", "c"], "c"))

    def test_same_item_repeated(self):
        one = ["only"]
        items = [one] * 8

        def run():
            n = 0
            for x in items:
                n += x is one
            return n

        for _ in range(HOT):
            self.assertEqual(run(), 8)

    def test_list_changed_while_walked(self):
        def grow():
            xs = [1, 2, 3]
            out = []
            for x in xs:
                out.append(x)
                if len(xs) < 6:
                    xs.append(x * 10)
            return out

        def shrink():
            xs = ["a", "b", "c", "d"]
            out = []
            for x in xs:
                out.append(x)
                if x == "b":
                    xs.pop()
                    xs.pop()
            return out

        def cleared():
            xs = [[1], [2], [3]]
            out = []
            for x in xs:
                out.append(x)
                xs.clear()
            return out

        for _ in range(HOT):
            self.assertEqual(grow(), [1, 2, 3, 10, 20, 30])
            self.assertEqual(shrink(), ["a", "b"])
            self.assertEqual(cleared(), [[1]])

    def test_nested_loops_share_a_variable(self):
        rows = [["a", "b"], ["c"], []]

        def run():
            out = []
            for x in rows:
                for x in x:
                    out.append(x)
            return out, x

        for _ in range(HOT):
            self.assertEqual(run(), (["a", "b", "c"], []))

    def test_break_continue_else(self):
        items = ["a", "b", "stop", "c"]

        def run(skip):
            out = []
            for x in items:
                if x == skip:
                    continue
                if x == "stop":
                    break
                out.append(x)
            else:
                out.append("done")
            return out, x

        for _ in range(HOT):
            self.assertEqual(run("a"), (["b"], "stop"))
            self.assertEqual(run("stop"), (["a", "b", "c", "done"], "c"))

    def test_variable_is_the_list(self):
        def run():
            xs = [[1], [2]]
            n = 0
            for xs in xs:
                n += xs[0]
            return n, xs

        for _ in range(HOT):
            self.assertEqual(run(), (3, [2]))

    def test_fresh_objects_each_step(self):
        def run():
            total = 0
            for t in [(i, i + 1) for i in range(8)]:
                total += t[1]
            for row in [[i] for i in range(8)]:
                total += row[0]
            return total

        for _ in range(HOT):
            self.assertEqual(run(), 36 + 28)

    def test_collected_cycles(self):
        def run():
            made = []
            for i in range(4):
                a = Node(i)
                a.v = a
                made.append(weakref.ref(a))
            for a in [Node(9)]:
                pass
            del a
            gc.collect()
            return sum(r() is not None for r in made)

        for _ in range(30):
            self.assertEqual(run(), 0)


class Callable:
    def __call__(self):
        return 1


class Hashed:
    def __init__(self, v):
        self.v = v

    def __hash__(self):
        return hash(self.v) + 1

    def __eq__(self, other):
        return isinstance(other, Hashed) and self.v == other.v


class Unhashable:
    __hash__ = None


class Magnitude:
    def __init__(self, v):
        self.v = v

    def __abs__(self):
        return ("abs", self.v)


def shout(x):
    return ("shout", x)


class BuiltinCallTest(unittest.TestCase):
    def test_callable(self):
        values = [1, "a", None, len, shout, Callable, Callable(), Node(1), [].append,
                  lambda: 0, int, 2.5, (1,), Node]
        want = [False, False, False, True, True, True, True, False, True, True, True,
                False, False, True]

        def run():
            out = []
            for v in values:
                out.append(callable(v))
            return out

        for _ in range(HOT):
            self.assertEqual(run(), want)

    def test_callable_gains_and_loses_call(self):
        class Late:
            pass

        obj = Late()

        def run():
            v = obj
            return callable(v)

        for _ in range(HOT):
            self.assertFalse(run())
        Late.__call__ = lambda self: 1
        for _ in range(HOT):
            self.assertTrue(run())
        del Late.__call__
        for _ in range(HOT):
            self.assertFalse(run())

    def test_id(self):
        values = [[1], "abc", (1, 2), Node(1), {1: 2}, shout, None, 5, 2.5, Node]

        def run():
            out = []
            for v in values:
                out.append(id(v))
            return out

        first = run()
        self.assertEqual(len(set(first)), len(values))
        for _ in range(HOT):
            self.assertEqual(run(), first)
        self.assertEqual(first[0], id(values[0]))

    def test_hash(self):
        values = [1, "a", 2.5, None, (1, "b"), True, b"x", Hashed(3), Node(1), frozenset((1,)),
                  10 ** 30, shout, Node]
        want = [hash(v) for v in values]
        self.assertEqual(want[7], hash(3) + 1)

        def run():
            out = []
            for v in values:
                out.append(hash(v))
            return out

        for _ in range(HOT):
            self.assertEqual(run(), want)

    def test_hash_raises(self):
        bad = [[1], {1: 2}, {1}, Unhashable(), ([1],), bytearray(b"x")]

        def run(v):
            return hash(v)

        for _ in range(HOT // 10):
            self.assertEqual(run("ok"), hash("ok"))
            for v in bad:
                with self.assertRaises(TypeError):
                    run(v)

    def test_abs_ord_chr(self):
        def run(n, c, i):
            return abs(n), ord(c), chr(i)

        for k in range(HOT):
            self.assertEqual(run(-k, "a", 97 + k % 5), (k, 97, "abcde"[k % 5]))
            self.assertEqual(run(-2.5, "\u00e9", 0x4E2D), (2.5, 233, "\u4e2d"))
            self.assertEqual(run(True, "z", 0), (1, 122, "\x00"))
            self.assertEqual(run(Magnitude(k), "0", 48), (("abs", k), 48, "0"))
            self.assertEqual(run(-(10 ** 30), b"a", 65), (10 ** 30, 97, "A"))
            self.assertEqual(run(3 - 4j, bytearray(b"b"), 66), (5.0, 98, "B"))

    def test_abs_ord_chr_raise(self):
        def run_abs(v):
            return abs(v)

        def run_ord(v):
            return ord(v)

        def run_chr(v):
            return chr(v)

        for _ in range(HOT // 10):
            self.assertEqual((run_abs(-1), run_ord("a"), run_chr(97)), (1, 97, "a"))
            with self.assertRaises(TypeError):
                run_abs("x")
            with self.assertRaises(TypeError):
                run_ord("ab")
            with self.assertRaises(TypeError):
                run_ord(5)
            with self.assertRaises(ValueError):
                run_chr(-1)
            with self.assertRaises(ValueError):
                run_chr(0x110000)
            with self.assertRaises(TypeError):
                run_chr("a")
        self.assertEqual(run_chr(0xD800), "\ud800")

    def test_rebound_builtins(self):
        import builtins

        def run(v):
            return callable(v), id(v) == id(v), abs(v)

        for _ in range(HOT):
            self.assertEqual(run(-3), (False, True, 3))
        g = run.__globals__
        g["callable"] = shout
        try:
            for _ in range(50):
                self.assertEqual(run(-3), (("shout", -3), True, 3))
        finally:
            del g["callable"]
        old = builtins.abs
        builtins.abs = shout
        try:
            for _ in range(50):
                self.assertEqual(run(-3), (False, True, ("shout", -3)))
        finally:
            builtins.abs = old
        for _ in range(HOT):
            self.assertEqual(run(-3), (False, True, 3))

    def test_unbound_argument(self):
        def run(flag):
            if flag:
                v = 1
            return callable(v)

        for _ in range(HOT):
            self.assertFalse(run(True))
        for _ in range(50):
            with self.assertRaises(UnboundLocalError):
                run(False)


class Rec:
    kind = "rec"

    def __init__(self, x, with_y=True):
        self.x = x
        if with_y:
            self.y = x * 2

    def meth(self):
        return self.x

    @property
    def double(self):
        return self.x * 2

    @property
    def touchy(self):
        if self.x < 0:
            raise AttributeError("negative")
        if self.x == 0:
            raise ValueError("zero")
        return self.x


class Hooked:
    def __init__(self):
        self.real = 1

    def __getattr__(self, name):
        if name.startswith("dyn_"):
            return name[4:]
        raise AttributeError(name)


class Watched:
    reads = 0

    def __init__(self):
        self.v = 5

    def __getattribute__(self, name):
        if name == "v":
            Watched.reads += 1
        return object.__getattribute__(self, name)


class Slotted:
    __slots__ = ("a", "b")

    def __init__(self):
        self.a = 1


class Text(str):
    pass


def has_y(o):
    return hasattr(o, "y")


def get_y(o):
    return getattr(o, "y")


def get_y_or(o):
    return getattr(o, "y", "none")


class AttrProbeTest(unittest.TestCase):
    def test_instance_values(self):
        recs = [Rec(i) for i in range(20)]

        def run():
            n = 0
            for r in recs:
                if hasattr(r, "y"):
                    n += getattr(r, "y") + getattr(r, "x", -1)
                if hasattr(r, "missing"):
                    n += 1000
                n += getattr(r, "missing", 1)
            return n

        want = sum(i * 2 + i + 1 for i in range(20))
        for _ in range(HOT):
            self.assertEqual(run(), want)

    def test_instances_with_and_without(self):
        recs = [Rec(i, i % 3 != 0) for i in range(12)]
        want_has = [i % 3 != 0 for i in range(12)]
        want_get = [i * 2 if i % 3 else "none" for i in range(12)]

        for _ in range(HOT):
            self.assertEqual([has_y(r) for r in recs], want_has)
            self.assertEqual([get_y_or(r) for r in recs], want_get)

    def test_missing_raises(self):
        r = Rec(1, False)
        full = Rec(2)
        for _ in range(HOT // 10):
            self.assertEqual(get_y(full), 4)
            with self.assertRaises(AttributeError) as cm:
                get_y(r)
            self.assertIn("y", str(cm.exception))
            self.assertEqual(cm.exception.name, "y")
            self.assertIs(cm.exception.obj, r)

    def test_attribute_comes_and_goes(self):
        r = Rec(3, False)
        for _ in range(HOT):
            self.assertFalse(has_y(r))
            self.assertEqual(get_y_or(r), "none")
        r.y = 9
        for _ in range(HOT):
            self.assertTrue(has_y(r))
            self.assertEqual(get_y(r), 9)
            self.assertEqual(get_y_or(r), 9)
        del r.y
        for _ in range(HOT):
            self.assertFalse(has_y(r))
            self.assertEqual(get_y_or(r), "none")
        r.__dict__["y"] = 4
        self.assertTrue(has_y(r))
        self.assertEqual(get_y(r), 4)
        r.__dict__ = {"other": 1}
        self.assertFalse(has_y(r))
        self.assertEqual(get_y_or(r), "none")
        r.__dict__ = {"y": 7}
        self.assertTrue(has_y(r))
        self.assertEqual(get_y(r), 7)

    def test_class_values_methods_and_properties(self):
        recs = [Rec(i + 1) for i in range(10)]

        def run():
            out = 0
            for r in recs:
                out += hasattr(r, "kind") + hasattr(r, "meth") + hasattr(r, "double")
                out += getattr(r, "double") + getattr(r, "meth")() + len(getattr(r, "kind"))
                out += getattr(r, "double", 0)
            return out

        want = sum(3 + (i + 1) * 2 + (i + 1) + 3 + (i + 1) * 2 for i in range(10))
        for _ in range(HOT):
            self.assertEqual(run(), want)

    def test_property_that_raises(self):
        def has(o):
            return hasattr(o, "touchy")

        def get(o):
            return getattr(o, "touchy", "dflt")

        good, bad, ugly = Rec(5), Rec(-1), Rec(0)
        for _ in range(HOT // 5):
            self.assertTrue(has(good))
            self.assertFalse(has(bad))
            self.assertEqual(get(good), 5)
            self.assertEqual(get(bad), "dflt")
            with self.assertRaises(ValueError):
                has(ugly)
            with self.assertRaises(ValueError):
                get(ugly)

    def test_class_changes_under_the_site(self):
        class Late:
            def __init__(self):
                self.y = 1

        objs = [Late() for _ in range(4)]
        empty = Late()
        del empty.y
        for _ in range(HOT):
            self.assertEqual([has_y(o) for o in objs], [True] * 4)
            self.assertFalse(has_y(empty))
            self.assertEqual(get_y_or(empty), "none")
        Late.y = "class"
        for _ in range(HOT):
            self.assertTrue(has_y(empty))
            self.assertEqual(get_y_or(empty), "class")
            self.assertEqual(get_y(objs[0]), 1)
        Late.y = property(lambda self: "prop")
        for _ in range(HOT):
            self.assertEqual(get_y(objs[0]), "prop")
            self.assertEqual(get_y_or(empty), "prop")
            self.assertTrue(has_y(empty))
        del Late.y
        for _ in range(HOT):
            self.assertEqual(get_y(objs[0]), 1)
            self.assertFalse(has_y(empty))
        Late.__getattr__ = lambda self, name: "hooked:" + name
        for _ in range(HOT):
            self.assertTrue(has_y(empty))
            self.assertEqual(get_y_or(empty), "hooked:y")
            self.assertEqual(get_y(objs[1]), 1)
        del Late.__getattr__
        for _ in range(HOT):
            self.assertFalse(has_y(empty))
            self.assertEqual(get_y_or(empty), "none")

    def test_class_reassigned(self):
        class One:
            def __init__(self):
                self.y = 1

        class Two:
            y = "two"

        o = One()
        for _ in range(HOT):
            self.assertEqual(get_y(o), 1)
        del o.y
        o.__class__ = Two
        for _ in range(HOT):
            self.assertEqual(get_y(o), "two")
            self.assertTrue(has_y(o))
        o.__class__ = One
        for _ in range(HOT):
            self.assertFalse(has_y(o))

    def test_hooks(self):
        h = Hooked()

        def run():
            return (hasattr(h, "real"), hasattr(h, "dyn_a"), hasattr(h, "nope"),
                    getattr(h, "dyn_b"), getattr(h, "nope", 0), getattr(h, "real", 0))

        for _ in range(HOT):
            self.assertEqual(run(), (True, True, False, "b", 0, 1))

        w = Watched()
        Watched.reads = 0

        def read():
            return hasattr(w, "v"), getattr(w, "v"), getattr(w, "v", None)

        for _ in range(HOT):
            self.assertEqual(read(), (True, 5, 5))
        self.assertEqual(Watched.reads, 3 * HOT)

    def test_slots(self):
        s = Slotted()

        def run():
            return (hasattr(s, "a"), hasattr(s, "b"), hasattr(s, "c"),
                    getattr(s, "a"), getattr(s, "b", "unset"), getattr(s, "c", "none"))

        for _ in range(HOT):
            self.assertEqual(run(), (True, False, False, 1, "unset", "none"))
        s.b = 2
        for _ in range(HOT):
            self.assertEqual(run(), (True, True, False, 1, 2, "none"))

    def test_other_receivers(self):
        import collections
        import types

        Point = collections.namedtuple("Point", "x y")
        values = [Point(1, 2), Text("abc"), "abc", [1], {"y": 1}, None, 5, types.SimpleNamespace(y=3),
                  Rec, len, Rec(1).meth, types, (1, 2)]
        want_has = [True, False, False, False, False, False, False, True, False, False, False,
                    False, False]
        want_get = [2, "none", "none", "none", "none", "none", "none", 3, "none", "none",
                    "none", "none", "none"]

        def run():
            return [hasattr(v, "y") for v in values], [getattr(v, "y", "none") for v in values]

        for _ in range(HOT):
            has, got = run()
            self.assertEqual(has, want_has)
            self.assertEqual(got, want_get)

        def upper(v):
            return hasattr(v, "upper"), getattr(v, "upper", None) is not None

        for _ in range(HOT):
            self.assertEqual(upper("a"), (True, True))
            self.assertEqual(upper(Text("a")), (True, True))
            self.assertEqual(upper(5), (False, False))

    def test_default_is_the_constant(self):
        r = Rec(1, False)

        def run():
            return getattr(r, "y", None), getattr(r, "y", ()), getattr(r, "y", 0), getattr(r, "y", "s")

        for _ in range(HOT):
            self.assertEqual(run(), (None, (), 0, "s"))

    def test_names_new_to_the_class(self):
        class Fresh:
            def __init__(self):
                self.a = 1

        def has(o):
            return hasattr(o, "zz")

        def get(o):
            return getattr(o, "zz", "none")

        objs = [Fresh() for _ in range(6)]
        for _ in range(HOT):
            self.assertEqual([has(o) for o in objs], [False] * 6)
            self.assertEqual([get(o) for o in objs], ["none"] * 6)
        objs[2].zz = "two"
        objs[4].b = 1
        objs[4].zz = "four"
        objs[5].b = 2
        for _ in range(HOT):
            self.assertEqual([has(o) for o in objs], [False, False, True, False, True, False])
            self.assertEqual([get(o) for o in objs],
                             ["none", "none", "two", "none", "four", "none"])
        del objs[2].a
        del objs[4].zz
        vars(objs[0])["zz"] = "zero"
        for _ in range(HOT):
            self.assertEqual([has(o) for o in objs], [True, False, True, False, False, False])
            self.assertEqual([get(o) for o in objs],
                             ["zero", "none", "two", "none", "none", "none"])

    def test_class_value_replaced(self):
        class Conf:
            level = "low"

            def __init__(self, own=None):
                self.name = "c"
                if own is not None:
                    self.level = own

        def get(o):
            return getattr(o, "level", "none")

        def has(o):
            return hasattr(o, "level")

        plain, own = Conf(), Conf("mine")
        for _ in range(HOT):
            self.assertEqual((get(plain), get(own)), ("low", "mine"))
            self.assertTrue(has(plain) and has(own))
        Conf.level = "high"
        for _ in range(HOT):
            self.assertEqual((get(plain), get(own)), ("high", "mine"))
        Conf.level = 3
        self.assertEqual((get(plain), get(own)), (3, "mine"))
        Conf.level = [1, 2]
        for _ in range(HOT):
            self.assertEqual((get(plain), get(own)), ([1, 2], "mine"))
        Conf.level = lambda self: "called"
        for _ in range(HOT):
            self.assertEqual((get(plain)(), get(own)), ("called", "mine"))
        Conf.level = property(lambda self: "prop")
        for _ in range(HOT):
            self.assertEqual((get(plain), get(own)), ("prop", "prop"))
        del Conf.level
        for _ in range(HOT):
            self.assertEqual((get(plain), get(own)), ("none", "mine"))
            self.assertEqual((has(plain), has(own)), (False, True))

    def test_methods_bound_and_shadowed(self):
        class M:
            def __init__(self, v):
                self.v = v

            def go(self):
                return self.v

        def get(o):
            return getattr(o, "go")

        a, b = M(1), M(2)
        for _ in range(HOT):
            ga, gb = get(a), get(b)
            self.assertIs(ga.__self__, a)
            self.assertIs(ga.__func__, M.__dict__["go"])
            self.assertEqual((ga(), gb()), (1, 2))
        b.go = lambda: "own"
        for _ in range(HOT):
            self.assertEqual((get(a)(), get(b)()), (1, "own"))
        M.go = lambda self: self.v * 10
        for _ in range(HOT):
            self.assertEqual((get(a)(), get(b)()), (10, "own"))
        del b.go
        for _ in range(HOT):
            self.assertEqual((get(a)(), get(b)()), (10, 20))

        class Sub(M):
            pass

        c = Sub(3)
        for _ in range(HOT):
            self.assertEqual((get(a)(), get(c)()), (10, 30))
        Sub.go = lambda self: "sub"
        for _ in range(HOT):
            self.assertEqual((get(a)(), get(c)()), (10, "sub"))

    def test_property_replaced_and_inherited(self):
        class P:
            def __init__(self, v):
                self.v = v

            @property
            def twice(self):
                return self.v * 2

        class Q(P):
            pass

        def get(o):
            return getattr(o, "twice", "none")

        def has(o):
            return hasattr(o, "twice")

        p, q = P(1), Q(5)
        for _ in range(HOT):
            self.assertEqual((get(p), get(q)), (2, 10))
            self.assertTrue(has(p) and has(q))
        p.__dict__["twice"] = "shadow"
        self.assertEqual(get(p), 2)
        P.twice = property(lambda self: self.v * 3)
        for _ in range(HOT):
            self.assertEqual((get(p), get(q)), (3, 15))
        Q.twice = "plain"
        for _ in range(HOT):
            self.assertEqual((get(p), get(q)), (3, "plain"))
        del P.twice
        for _ in range(HOT):
            self.assertEqual((get(p), get(q)), ("shadow", "plain"))

    def test_slots_with_hook_and_dict(self):
        class S:
            __slots__ = ("a", "b", "__dict__")

            def __init__(self):
                self.a = 1

        class H:
            __slots__ = ("a", "b")

            def __init__(self):
                self.a = 1

            def __getattr__(self, name):
                return "hook:" + name

        def probe(o):
            return hasattr(o, "a"), hasattr(o, "b"), hasattr(o, "c"), getattr(o, "b", "none"), \
                getattr(o, "c", "none")

        s, h = S(), H()
        for _ in range(HOT):
            self.assertEqual(probe(s), (True, False, False, "none", "none"))
            self.assertEqual(probe(h), (True, True, True, "hook:b", "hook:c"))
        s.c = 3
        s.b = 2
        h.b = 5
        for _ in range(HOT):
            self.assertEqual(probe(s), (True, True, True, 2, 3))
            self.assertEqual(probe(h), (True, True, True, 5, "hook:c"))
        del s.b
        del h.b
        for _ in range(HOT):
            self.assertEqual(probe(s), (True, False, True, "none", 3))
            self.assertEqual(probe(h), (True, True, True, "hook:b", "hook:c"))

    def test_many_classes_at_one_site(self):
        classes = []
        for k in range(6):
            ns = {"tag": k} if k % 2 else {}
            classes.append(type("K%d" % k, (), ns))
        objs = [c() for c in classes]
        for k, o in enumerate(objs):
            if k % 3 == 0:
                o.tag = "own%d" % k
        want = ["own0", 1, "none", "own3", "none", 5]

        def run():
            return [getattr(o, "tag", "none") for o in objs], [hasattr(o, "tag") for o in objs]

        for _ in range(HOT):
            got, has = run()
            self.assertEqual(got, want)
            self.assertEqual(has, [w != "none" for w in want])

    def test_dunder_probes(self):
        class Plain:
            def __init__(self):
                self.x = 1

        class Iter(Plain):
            def __iter__(self):
                return iter(())

        def probe(o):
            return hasattr(o, "__iter__"), getattr(o, "__len__", None) is None, \
                hasattr(o, "__dict__"), hasattr(o, "__hash__")

        a, b = Plain(), Iter()
        for _ in range(HOT):
            self.assertEqual(probe(a), (False, True, True, True))
            self.assertEqual(probe(b), (True, True, True, True))
        a.__iter__ = lambda: iter(())
        for _ in range(HOT):
            self.assertEqual(probe(a), (True, True, True, True))
        del a.__iter__
        Plain.__len__ = lambda self: 0
        for _ in range(HOT):
            self.assertEqual(probe(a), (False, False, True, True))
            self.assertEqual(probe(b), (True, False, True, True))
        del Plain.__len__
        Plain.__getattr__ = lambda self, name: 1
        for _ in range(HOT):
            self.assertEqual(probe(a), (True, False, True, True))
        del Plain.__getattr__
        for _ in range(HOT):
            self.assertEqual(probe(a), (False, True, True, True))

    def test_exception_instances(self):
        errs = [ValueError("a"), KeyError("k"), OSError(2, "x")]

        class Mine(Exception):
            pass

        errs.append(Mine("m"))

        def probe(e):
            return hasattr(e, "__notes__"), getattr(e, "__notes__", None), hasattr(e, "errno"), \
                getattr(e, "extra", "none")

        for _ in range(HOT):
            self.assertEqual([probe(e) for e in errs],
                             [(False, None, False, "none"), (False, None, False, "none"),
                              (False, None, True, "none"), (False, None, False, "none")])
        errs[0].add_note("n0")
        errs[3].add_note("n3")
        errs[3].extra = 1
        for _ in range(HOT):
            self.assertEqual([probe(e) for e in errs],
                             [(True, ["n0"], False, "none"), (False, None, False, "none"),
                              (False, None, True, "none"), (True, ["n3"], False, 1)])

    def test_rebound_and_unbound(self):
        r = Rec(1)

        def run(o):
            return hasattr(o, "y"), getattr(o, "y", 0)

        for _ in range(HOT):
            self.assertEqual(run(r), (True, 2))
        g = run.__globals__
        g["hasattr"] = lambda o, n: "mine"
        try:
            for _ in range(50):
                self.assertEqual(run(r), ("mine", 2))
        finally:
            del g["hasattr"]
        for _ in range(HOT):
            self.assertEqual(run(r), (True, 2))

        def unbound(flag):
            if flag:
                o = r
            return hasattr(o, "y")

        for _ in range(HOT):
            self.assertTrue(unbound(True))
        for _ in range(50):
            with self.assertRaises(UnboundLocalError):
                unbound(False)


class Trace:
    log = []

    def __init__(self, tag):
        self.tag = tag

    def __del__(self):
        Trace.log.append(self.tag)


class Eq:
    calls = 0

    def __init__(self, v):
        self.v = v

    def __eq__(self, other):
        Eq.calls += 1
        return self.v == other

    __hash__ = None


class StrLoopTest(unittest.TestCase):
    def test_ascii(self):
        def run(s):
            out = []
            for ch in s:
                out.append(ch)
            return out

        text = "The quick brown fox, 0123456789!"
        for _ in range(HOT):
            self.assertEqual(run(text), list(text))
            self.assertEqual(run(""), [])
            self.assertEqual(run("a"), ["a"])
        got = run(text)
        self.assertTrue(all(type(c) is str and len(c) == 1 for c in got))
        self.assertIs(got[0], "T")

    def test_mixed_strings_at_one_site(self):
        def count(s):
            n = 0
            last = None
            for ch in s:
                n += 1
                last = ch
            return n, last

        cases = [("abc", (3, "c")), ("h\u00e9llo", (5, "o")), ("\u4e2d\u6587x", (3, "x")),
                 ("x\U0001f600", (2, "\U0001f600")), ("", (0, None)), ("\x7f\x80\xff", (3, "\xff")),
                 ("a\x00b", (3, "b")), ("z" * 300, (300, "z"))]
        for _ in range(HOT // 4):
            for s, want in cases:
                self.assertEqual(count(s), want)

    def test_other_iterables_at_a_string_site(self):
        def join(it):
            out = ""
            for ch in it:
                out += str(ch)
            return out

        for _ in range(HOT):
            self.assertEqual(join("abc"), "abc")
        self.assertEqual(join(["x", 1, None]), "x1None")
        self.assertEqual(join(("p", "q")), "pq")
        self.assertEqual(join(range(3)), "012")
        self.assertEqual(join(iter("xyz")), "xyz")
        self.assertEqual(join(c for c in "gen"), "gen")
        self.assertEqual(join({"k": 1}), "k")
        for _ in range(HOT):
            self.assertEqual(join("abc"), "abc")

    def test_variable_held_a_last_reference(self):
        def run(s, tag):
            ch = Trace(tag)
            for ch in s:
                Trace.log.append("in:" + ch)
            return ch

        for k in range(HOT // 10):
            Trace.log.clear()
            self.assertEqual(run("ab", k), "b")
            self.assertEqual(Trace.log, [k, "in:a", "in:b"])
            Trace.log.clear()
            last = run("", k)
            self.assertEqual(Trace.log, [])
            self.assertEqual(last.tag, k)
            del last
            self.assertEqual(Trace.log, [k])

    def test_break_continue_else_and_nesting(self):
        def run(s):
            pairs = 0
            vowels = 0
            for a in s:
                if a == " ":
                    continue
                if a == "!":
                    break
                if a in "aeiou":
                    vowels += 1
                for b in s:
                    if b == a:
                        pairs += 1
            else:
                return pairs, vowels, "else"
            return pairs, vowels, "broke"

        for _ in range(HOT // 4):
            self.assertEqual(run("a bb a"), (8, 2, "else"))
            self.assertEqual(run("ab!ab"), (4, 1, "broke"))

    def test_str_subclass_and_iterator_objects(self):
        class S(str):
            pass

        class Loud(str):
            def __iter__(self):
                return iter(self.upper())

        def run(s):
            return [c for c in s], "".join(c for c in s)

        def loop(s):
            out = []
            for c in s:
                out.append(c)
            return out

        for _ in range(HOT):
            self.assertEqual(loop(S("abc")), ["a", "b", "c"])
            self.assertEqual(loop(Loud("abc")), ["A", "B", "C"])
            self.assertEqual(run("xy"), (["x", "y"], "xy"))
        it = iter("hello")
        self.assertEqual(next(it), "h")
        self.assertEqual(loop(it), ["e", "l", "l", "o"])
        self.assertEqual(loop(it), [])

    def test_characters_are_the_usual_objects(self):
        def chars(s):
            d = {}
            for ch in s:
                d[ch] = d.get(ch, 0) + 1
            return d

        for _ in range(HOT):
            self.assertEqual(chars("mississippi"), {"m": 1, "i": 4, "s": 4, "p": 2})
        self.assertEqual(sorted(chars("ba")), ["a", "b"])
        self.assertEqual([c.upper() + c * 2 for c in "ab"], ["Aaa", "Bbb"])


class MembershipTest(unittest.TestCase):
    def test_scalar_needles_in_lists(self):
        ints = list(range(50))
        mixed = [None, "a", b"b", True, 7, 2.5, "zz"]

        def probe(xs, v):
            return v in xs, v not in xs

        for _ in range(HOT):
            self.assertEqual(probe(ints, 49), (True, False))
            self.assertEqual(probe(ints, 50), (False, True))
            self.assertEqual(probe(ints, "7"), (False, True))
            self.assertEqual(probe(mixed, 1), (True, False))
            self.assertEqual(probe(mixed, 7), (True, False))
            self.assertEqual(probe(mixed, 2), (False, True))
            self.assertEqual(probe(mixed, "zz"), (True, False))
            self.assertEqual(probe(mixed, "b"), (False, True))
            self.assertEqual(probe(mixed, 2.5), (True, False))
            self.assertEqual(probe(mixed, None), (True, False))
            self.assertEqual(probe([], 1), (False, True))
        self.assertEqual(probe([1.0, 2.0], 2), (True, False))
        self.assertEqual(probe([10 ** 30, 3], 10 ** 30), (True, False))
        self.assertEqual(probe([2 ** 64, 5], 5), (True, False))
        self.assertEqual(probe([1 + 0j, "x"], 1), (True, False))
        self.assertEqual(probe([False, 0.0], 0), (True, False))

    def test_items_with_their_own_eq(self):
        xs = [1, 2, Eq(9), "s", Eq("t")]

        def probe(v):
            return v in xs

        for k in range(HOT // 4):
            Eq.calls = 0
            self.assertTrue(probe(2))
            self.assertEqual(Eq.calls, 0)
            self.assertTrue(probe(9))
            self.assertEqual(Eq.calls, 1)
            Eq.calls = 0
            self.assertTrue(probe("t"))
            self.assertEqual(Eq.calls, 2)
            Eq.calls = 0
            self.assertFalse(probe("nope"))
            self.assertEqual(Eq.calls, 2)

    def test_nan_and_identity(self):
        nan = float("nan")
        xs = [1, nan, "a"]

        def probe(v):
            return v in xs

        for _ in range(HOT):
            self.assertTrue(probe(nan))
            self.assertFalse(probe(float("nan")))
            self.assertTrue(probe(1))
        self.assertEqual([1, nan] == [1, nan], True)
        self.assertEqual(nan == nan, False)
        self.assertEqual(xs.count(nan), 1)
        self.assertEqual(xs.index("a"), 2)

    def test_list_changes_between_probes(self):
        xs = []

        def probe(v):
            return v in xs

        for i in range(HOT):
            self.assertFalse(probe(i))
            xs.append(i)
            self.assertTrue(probe(i))
            if len(xs) > 40:
                del xs[:20]
                self.assertFalse(probe(i - 30))

    def test_scalar_equality(self):
        def eq(a, b):
            return a == b, a != b, [a] == [b], (a,) == (b,), {1: a} == {1: b}

        for _ in range(HOT):
            self.assertEqual(eq(1, 1), (True, False, True, True, True))
            self.assertEqual(eq(1, 2), (False, True, False, False, False))
            self.assertEqual(eq("a", "a"), (True, False, True, True, True))
            self.assertEqual(eq("a", "b"), (False, True, False, False, False))
            self.assertEqual(eq(1.5, 1.5), (True, False, True, True, True))
            self.assertEqual(eq(1, 1.0), (True, False, True, True, True))
            self.assertEqual(eq(1, True), (True, False, True, True, True))
            self.assertEqual(eq("1", 1), (False, True, False, False, False))


class OpaqueLoopTest(unittest.TestCase):
    def test_tuple_and_dict_loops_by_typed_work(self):
        tup = tuple(range(10))
        d = {i: i * 2 for i in range(10)}

        def none(n):
            c = 0
            for i in range(n):
                for x in tup:
                    pass
                c += 1
            return c

        def one(n):
            t = 0
            for i in range(n):
                for x in tup:
                    t += x
            return t

        def three(n):
            t = 0
            for i in range(n):
                for x in tup:
                    t += x * x + x
            return t

        def five(n):
            t = 0
            for i in range(n):
                for x in tup:
                    t += (x * x + x) * 3 - x
            return t

        def keys(n):
            t = 0
            for i in range(n):
                for k in d:
                    t += k
            return t

        def values(n):
            t = 0
            for i in range(n):
                for v in d.values():
                    t += v * v + v
            return t

        def compare(n):
            c = 0
            for i in range(n):
                for x in tup:
                    if x > 4:
                        c += 1
            return c

        n = HOT * 4
        self.assertEqual(none(n), n)
        self.assertEqual(one(n), 45 * n)
        self.assertEqual(three(n), 330 * n)
        self.assertEqual(five(n), 945 * n)
        self.assertEqual(keys(n), 45 * n)
        self.assertEqual(values(n), 1230 * n)
        self.assertEqual(compare(n), 5 * n)

    def test_tuple_loop_with_mixed_items(self):
        tup = (1, 2.5, "x", None, (1, 2), 7)

        def run(n):
            ints = 0
            seen = []
            for i in range(n):
                for x in tup:
                    if type(x) is int:
                        ints += x
                    elif i == 0:
                        seen.append(x)
            return ints, seen

        self.assertEqual(run(HOT * 4), (8 * HOT * 4, [2.5, "x", None, (1, 2)]))


def pick3(a, b, c):
    return a


def add3(a, b, c=10):
    return a + b + c


def looped(a, b):
    t = 0
    for i in range(b):
        t += a
    return t


class PartialCallTest(unittest.TestCase):
    def test_positional_leaf(self):
        import functools

        p = functools.partial(pick3, 1, 2)
        q = functools.partial(add3, 5)
        r = functools.partial(add3)

        def run(i):
            return p(i), q(i), q(i, i), r(i, 1), r(1, i, 2)

        for i in range(HOT):
            self.assertEqual(run(i), (1, 15 + i, 5 + 2 * i, i + 11, i + 3))

    def test_stored_keywords_and_call_keywords(self):
        import functools

        p = functools.partial(add3, c=1)
        q = functools.partial(add3, 1, c=2)

        def run(i):
            return p(i, 2), q(i), q(i, c=5), p(i, b=3), p(a=i, b=4)

        for i in range(HOT):
            self.assertEqual(run(i), (i + 3, i + 3, i + 6, i + 4, i + 5))

    def test_errors(self):
        import functools

        p = functools.partial(pick3, 1, 2)
        q = functools.partial(add3, 1)

        def call(f, *args):
            return f(*args)

        def direct(i):
            return p(i)

        def bad_count():
            return p(1, 2)

        def bad_types():
            return q("x")

        for i in range(HOT):
            self.assertEqual(direct(i), 1)
        for _ in range(50):
            with self.assertRaises(TypeError):
                bad_count()
            with self.assertRaises(TypeError):
                bad_types()
            with self.assertRaises(TypeError):
                p()
        for i in range(HOT):
            self.assertEqual(direct(i), 1)

    def test_other_functions_behind_a_partial(self):
        import functools
        import operator

        loop = functools.partial(looped, 3)
        add = functools.partial(operator.add, 10)
        conv = functools.partial(int, base=16)
        meth = functools.partial("-".join)
        cls = functools.partial(Rec, with_y=False)
        nested = functools.partial(functools.partial(add3, 1), 2)
        gen = functools.partial(lambda n: (k for k in range(n)))

        def run(i):
            return (loop(4), add(i), conv("ff"), meth(["a", "b"]), cls(i).x, nested(), nested(c=i),
                    list(gen(2)))

        for i in range(HOT):
            self.assertEqual(run(i), (12, 10 + i, 255, "a-b", i, 13, 3 + i, [0, 1]))

    def test_subclass_placeholder_and_changes(self):
        import functools

        class P(functools.partial):
            pass

        class Loud(functools.partial):
            def __call__(self, *args, **kw):
                return ("loud", super().__call__(*args, **kw))

        sub = P(pick3, "s", 2)
        loud = Loud(pick3, "l", 2)

        def run(f, i):
            return f(i)

        for i in range(HOT):
            self.assertEqual(run(sub, i), "s")
            self.assertEqual(run(loud, i), ("loud", "l"))
        if hasattr(functools, "Placeholder"):
            ph = functools.partial(pick3, functools.Placeholder, "b")
            def two(f, i):
                return f(i, "c")

            for i in range(HOT):
                self.assertEqual(two(ph, i), i)
        p = functools.partial(pick3, 1, 2)
        for i in range(HOT):
            self.assertEqual(run(p, i), 1)
        p.__setstate__((add3, (7,), {}, None))
        for i in range(HOT):
            self.assertEqual(run(p, i), 17 + i)
        self.assertEqual((p.func, p.args, p.keywords), (add3, (7,), {}))

    def test_partial_holding_the_last_reference(self):
        import functools

        log = []

        class Noisy:
            def __init__(self, tag):
                self.tag = tag

            def __del__(self):
                log.append(self.tag)

        def ident(a, b):
            return b

        def run(i):
            return functools.partial(ident, Noisy(i))(i), len(log)

        for i in range(HOT // 4):
            log.clear()
            got = run(i)
            self.assertEqual(got, (i, 1))
            self.assertEqual(log, [i])

    def test_recursion_through_a_partial(self):
        import functools

        def down(n, acc):
            if n == 0:
                return acc
            return step(n - 1)

        step = functools.partial(down, acc="done")

        for _ in range(HOT // 10):
            self.assertEqual(step(30), "done")


class TinyCallbackTest(unittest.TestCase):
    def test_identity_and_constant_callbacks(self):
        ident = lambda v: v
        const = lambda v: "k"
        small = lambda v: 7
        second = lambda a, b: b
        items = [1, "s", (1, 2), None, 2.5, [3]]

        def run():
            return (
                list(map(ident, items)),
                list(map(const, items)),
                list(map(small, items)),
                list(map(second, items, reversed(items))),
                list(filter(ident, items)),
                sorted([3, 1, 2], key=ident),
                max(["bb", "a", "ccc"], key=ident),
                any(map(ident, [0, "", None])),
                all(map(ident, [1, "x", (0,)])),
            )

        want = (
            items,
            ["k"] * 6,
            [7] * 6,
            items[::-1],
            [1, "s", (1, 2), 2.5, [3]],
            [1, 2, 3],
            "ccc",
            False,
            True,
        )
        for _ in range(HOT):
            self.assertEqual(run(), want)

    def test_identity_keeps_the_object(self):
        ident = lambda v: v
        objs = [object() for _ in range(4)]
        for _ in range(HOT):
            got = list(map(ident, objs))
            self.assertTrue(all(a is b for a, b in zip(got, objs)))

    def test_wrong_argument_counts_raise(self):
        ident = lambda v: v
        const = lambda: 1
        dflt = lambda v, w=5: w
        for _ in range(HOT):
            self.assertEqual(list(map(ident, [1, 2])), [1, 2])
            self.assertEqual(list(map(dflt, [1, 2])), [5, 5])
            self.assertEqual(list(map(dflt, [1, 2], [3, 4])), [3, 4])
        for _ in range(20):
            with self.assertRaises(TypeError):
                list(map(ident, [1], [2]))
            with self.assertRaises(TypeError):
                list(map(const, [1]))
            with self.assertRaises(TypeError):
                list(map(dflt, [1], [2], [3]))

    def test_methods_that_return_self_or_a_constant(self):
        class C:
            def me(self):
                return self

            def one(self):
                return 1

            def arg(self, x):
                return x

        cs = [C() for _ in range(5)]
        c = cs[0]
        for i in range(HOT):
            self.assertTrue(all(a is b for a, b in zip(map(C.me, cs), cs)))
            self.assertEqual(list(map(C.one, cs)), [1] * 5)
            self.assertEqual(list(map(c.arg, [i, "x"])), [i, "x"])
            self.assertIs(sorted(cs, key=C.one)[0], c)

    def test_identity_callback_under_a_trace(self):
        import sys

        ident = lambda v: v
        seen = []

        def tracer(frame, event, arg):
            if event == "call" and frame.f_code is ident.__code__:
                seen.append(event)
            return None

        for _ in range(HOT):
            list(map(ident, [1, 2, 3]))
        old = sys.gettrace()
        sys.settrace(tracer)
        try:
            list(map(ident, [1, 2, 3]))
        finally:
            sys.settrace(old)
        self.assertEqual(len(seen), 3)
        for _ in range(HOT):
            self.assertEqual(list(map(ident, [1, 2, 3])), [1, 2, 3])


class FilterPredicateTest(unittest.TestCase):
    def test_leaf_predicates_over_sequences(self):
        odd = lambda v: v & 1
        third = lambda v: v % 3 == 0
        half = lambda v: v // 2
        shifted = lambda v: v >> 1
        mixed = lambda v: v ^ 5
        either = lambda v: v | 0
        data = list(range(-6, 12))
        tup = tuple(data)

        def run():
            return (
                list(filter(odd, data)),
                list(filter(third, tup)),
                list(filter(half, data)),
                list(filter(shifted, tup)),
                list(filter(mixed, range(8))),
                list(filter(either, data)),
                list(filter(lambda c: c > "b", "abcd")),
                list(filter(lambda k: k % 2, {1: "a", 2: "b", 3: "c"})),
                sorted(filter(odd, {1, 2, 3, 4, 5})),
            )

        want = (
            [v for v in data if v & 1],
            [v for v in data if v % 3 == 0],
            [v for v in data if v // 2],
            [v for v in data if v >> 1],
            [v for v in range(8) if v ^ 5],
            [v for v in data if v | 0],
            ["c", "d"],
            [1, 3],
            [1, 3, 5],
        )
        for _ in range(HOT):
            self.assertEqual(run(), want)

    def test_int_operations_match_python_semantics(self):
        ops = [
            lambda a, b: a & b,
            lambda a, b: a | b,
            lambda a, b: a ^ b,
            lambda a, b: a % b,
            lambda a, b: a // b,
            lambda a, b: a >> b,
        ]
        slow = ["__and__", "__or__", "__xor__", "__mod__", "__floordiv__", "__rshift__"]
        values = [0, 1, 2, 3, 7, 63, 64, 65, -1, -2, -7, -64, 2**62, -(2**62), 2**63 - 1, -(2**63)]
        for _ in range(HOT // 20):
            for op, name in zip(ops, slow):
                for a in values:
                    for b in values:
                        try:
                            want = getattr(int, name)(a, b)
                        except (ZeroDivisionError, ValueError, OverflowError) as e:
                            with self.assertRaises(type(e)):
                                list(map(op, [a], [b]))
                            continue
                        self.assertEqual(list(map(op, [a], [b])), [want], (name, a, b))

    def test_mixed_operands(self):
        bit = lambda a, b: a & b
        mod = lambda a, b: a % b
        div = lambda a, b: a // b
        for _ in range(HOT):
            self.assertEqual(list(map(bit, [True, 6, {1, 2}], [3, False, {2, 3}])), [1, 0, {2}])
            self.assertEqual(list(map(mod, [7.5, "%d!", 7, 2**70], [2, 3, 2.0, 7])), [1.5, "3!", 1.0, 2**70 % 7])
            self.assertEqual(list(map(div, [7.5, 7, 2**70, True], [2, 2.0, 3, 1])), [3.0, 3.0, 2**70 // 3, 1])

    def test_predicate_results_that_are_objects(self):
        class Flag:
            def __init__(self, on):
                self.on = on

            def __bool__(self):
                return self.on

        flags = [Flag(True), Flag(False), Flag(True)]
        pick = lambda i: flags[i]
        attr = lambda f: f.on
        me = lambda f: f
        for _ in range(HOT):
            self.assertEqual(list(filter(pick, [0, 1, 2])), [0, 2])
            self.assertEqual(list(filter(attr, flags)), [flags[0], flags[2]])
            self.assertEqual(list(filter(me, flags)), [flags[0], flags[2]])
            self.assertEqual(list(filter(lambda v: [v] * v, [0, 1, 2])), [1, 2])

    def test_predicate_that_raises_or_changes_the_source(self):
        div = lambda v: 10 // v
        for _ in range(HOT):
            self.assertEqual(list(filter(div, [1, 20, 5])), [1, 5])
        for _ in range(20):
            it = filter(div, [1, 0, 5])
            self.assertEqual(next(it), 1)
            with self.assertRaises(ZeroDivisionError):
                next(it)
            self.assertEqual(next(it), 5)
            with self.assertRaises(StopIteration):
                next(it)
        odd = lambda v: v & 1
        for _ in range(HOT // 4):
            xs = [1, 2, 3]
            it = filter(odd, xs)
            self.assertEqual(next(it), 1)
            xs.append(5)
            self.assertEqual(list(it), [3, 5])
            xs.append(7)
            self.assertEqual(list(it), [])

    def test_predicate_with_released_items(self):
        log = []

        class Tracked:
            def __init__(self, n):
                self.n = n

            def __del__(self):
                log.append(self.n)

        odd = lambda t: t.n & 1
        for _ in range(HOT // 8):
            log.clear()
            kept = list(filter(odd, [Tracked(k) for k in range(5)]))
            self.assertEqual([t.n for t in kept], [1, 3])
            self.assertEqual(sorted(log), [0, 2, 4])
            del kept
            self.assertEqual(sorted(log), [0, 1, 2, 3, 4])


if __name__ == "__main__":
    unittest.main()
