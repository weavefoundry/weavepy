"""Instances made and freed over and over.

A class may keep a dead instance's storage for the next one, and remember
where a call's arguments go.  Nothing of the dead instance may show in its
successor, and a change to the class, its __init__ or the function's defaults
must be seen by the very next call.
"""

import copy
import gc
import pickle
import sys
import threading
import unittest
import weakref

N = 300


class Slotted:
    __slots__ = ("x", "y", "z")

    def __init__(self, x, y, z):
        self.x = x
        self.y = y
        self.z = z


class Plain:
    def __init__(self, x, y, z):
        self.x = x
        self.y = y
        self.z = z


class Swapped:
    def __init__(self, a, b):
        self.second = b
        self.first = a


class SwappedSlots:
    __slots__ = ("first", "second", "third")

    def __init__(self, a, b):
        self.second = b
        self.first = a


class Key:
    """Hashed by its value, which a table records beside the key."""

    def __init__(self, v):
        self.v = v

    def __hash__(self):
        return hash(self.v)

    def __eq__(self, other):
        return isinstance(other, Key) and self.v == other.v


class SlotKey(Key):
    __slots__ = ()


class Same(Key):
    """Every one in the same bucket."""

    def __hash__(self):
        return 7

    def __eq__(self, other):
        return isinstance(other, Same) and self.v == other.v


class Node:
    def __init__(self, value, next=None):
        self.value = value
        self.next = next
        self.seen = False
        self.name = "node"
        self.count = 0


class SlotNode:
    __slots__ = ("value", "left", "right", "depth")

    def __init__(self, value, depth=0):
        self.value = value
        self.left = None
        self.right = None
        self.depth = depth


def fields(o):
    return (o.x, o.y, o.z)


class FreshState(unittest.TestCase):
    def test_values(self):
        for cls in (Slotted, Plain):
            for i in range(N):
                v = cls(i, str(i), [i])
                self.assertEqual(fields(v), (i, str(i), [i]))

    def test_argument_order(self):
        for cls in (Swapped, SwappedSlots):
            for i in range(N):
                v = cls(i, -i)
                self.assertEqual((v.first, v.second), (i, -i))
        for i in range(N):
            v = SwappedSlots(1, 2)
            self.assertFalse(hasattr(v, "third"))
            v.third = i
            self.assertEqual(v.third, i)

    def test_constants_and_defaults(self):
        prev = None
        for i in range(N):
            n = Node(i)
            self.assertEqual(vars(n), {"value": i, "next": None, "seen": False,
                                       "name": "node", "count": 0})
            n.count += 1
            n.seen = True
            n.name = "changed"
            n = Node(i, prev)
            self.assertIs(n.next, prev)
            self.assertEqual((n.count, n.seen, n.name), (0, False, "node"))
            prev = Node(i)
            s = SlotNode(i)
            self.assertEqual((s.value, s.left, s.right, s.depth),
                             (i, None, None, 0))
            s.left = s.right = n
            s.depth = 9
            s = SlotNode(i, 4)
            self.assertEqual((s.value, s.left, s.right, s.depth),
                             (i, None, None, 4))

    def test_extra_attribute_does_not_survive(self):
        for i in range(N):
            v = Plain(1, 2, 3)
            self.assertFalse(hasattr(v, "extra"))
            self.assertEqual(list(vars(v)), ["x", "y", "z"])
            v = Plain(1, 2, 3)
            v.extra = i
            self.assertEqual(v.extra, i)
            del v
            v = Plain(4, 5, 6)
            with self.assertRaises(AttributeError):
                v.extra

    def test_deleted_attribute_is_back(self):
        for cls in (Slotted, Plain):
            for i in range(N):
                v = cls(1, 2, 3)
                del v.y
                self.assertFalse(hasattr(v, "y"))
                v = cls(4, 5, 6)
                self.assertEqual(fields(v), (4, 5, 6))

    def test_dict_handle_outlives(self):
        kept = []
        for i in range(N):
            v = Plain(i, i + 1, i + 2)
            kept.append(v.__dict__)
            v = Plain(0, 0, 0)
        for i, d in enumerate(kept):
            self.assertEqual(d, {"x": i, "y": i + 1, "z": i + 2})

    def test_replaced_dict(self):
        for i in range(N):
            v = Plain(1, 2, 3)
            v.__dict__ = {"x": i}
            self.assertFalse(hasattr(v, "y"))
            v = Plain(1, 2, 3)
            self.assertEqual(vars(v), {"x": 1, "y": 2, "z": 3})
            v.__dict__.clear()
            v = Plain(1, 2, 3)
            self.assertEqual(fields(v), (1, 2, 3))

    def test_kept_instances_are_distinct(self):
        for cls in (Slotted, Plain):
            for _ in range(3):
                kept = [cls(i, i, i) for i in range(N)]
                self.assertEqual(len({id(v) for v in kept}), N)
                self.assertEqual([v.x for v in kept], list(range(N)))
                del kept


class Keys(unittest.TestCase):
    def test_hash_does_not_survive(self):
        for cls in (Key, SlotKey, Same):
            for i in range(N * 3):
                xs = (1, 2, 3, 2, 1)
                self.assertEqual(len({cls(x) for x in xs}), 3)
                self.assertEqual({cls(1), cls(2)} & {cls(2), cls(3)}, {cls(2)})
                self.assertEqual({cls(i), cls(i + 1)} - {cls(i)}, {cls(i + 1)})
                d = {cls(x): x for x in xs}
                self.assertEqual(len(d), 3)
                self.assertEqual([d[cls(x)] for x in xs], [1, 2, 3, 2, 1])
                self.assertNotIn(cls(4), d)
                d[cls(4)] = 4
                d[cls(4)] = 5
                self.assertEqual((len(d), d.pop(cls(4))), (4, 5))

    def test_keys_in_turn(self):
        seen = set()
        for i in range(N * 3):
            k = Key(i % 50)
            if i < 50:
                self.assertNotIn(k, seen)
            else:
                self.assertIn(k, seen)
            seen.add(k)
        self.assertEqual(len(seen), 50)
        self.assertEqual(sorted(k.v for k in seen), list(range(50)))

    def test_by_identity(self):
        seen = {}
        for i in range(N):
            p = Plain(i, i, i)
            self.assertNotIn(p, seen)
            if i % 3 == 0:
                seen[p] = i
        self.assertEqual([p.x for p in seen], list(range(0, N, 3)))


class Lifetimes(unittest.TestCase):
    def test_values_released(self):
        class Token:
            pass
        for cls in (Slotted, Plain):
            for i in range(N):
                t = Token()
                r = weakref.ref(t)
                v = cls(t, 0, 0)
                del t
                self.assertIsNotNone(r())
                del v
                gc.collect(0) if i == 0 else None
                self.assertIsNone(r())

    def test_nested_same_class(self):
        for cls in (Slotted, Plain):
            for i in range(N):
                v = cls(cls(cls(i, 0, 0), cls(1, 1, 1), 0), 0, 0)
                self.assertEqual(v.x.x.x, i)
                self.assertEqual(fields(v.x.y), (1, 1, 1))

    def test_long_chain(self):
        for cls in (Node, SlotNode):
            head = None
            for i in range(50000):
                n = cls(i)
                if cls is Node:
                    n.next = head
                else:
                    n.left = head
                head = n
            del head, n
            self.assertEqual(cls(7).value, 7)

    def test_finalizers_of_values(self):
        log = []

        class Loud:
            def __init__(self, n):
                self.n = n

            def __del__(self):
                log.append(self.n)
        for i in range(20):
            v = Plain(Loud((i, 0)), Loud((i, 1)), None)
            del v
        self.assertEqual(sorted(log), [(i, j) for i in range(20)
                                       for j in (0, 1)])

    def test_del_added_later(self):
        class P:
            def __init__(self, a):
                self.a = a
        for i in range(N):
            P(i)
        log = []
        P.__del__ = lambda self: log.append(self.a)
        for i in range(5):
            P(i)
        self.assertEqual(log, [0, 1, 2, 3, 4])
        del P.__del__
        for i in range(5):
            P(i)
        self.assertEqual(len(log), 5)

    def test_resurrection(self):
        saved = []

        class R:
            def __init__(self, a):
                self.a = a

            def __del__(self):
                saved.append(self)
        for i in range(10):
            R(i)
        self.assertEqual([r.a for r in saved], list(range(10)))

    def test_weak_references(self):
        class W:
            def __init__(self, a):
                self.a = a
        for i in range(N):
            v = W(i)
            hits = []
            r = weakref.ref(v, hits.append)
            self.assertIs(r(), v)
            del v
            self.assertIsNone(r())
            self.assertEqual(hits, [r])
            v = W(-i)
            self.assertIsNone(r())
            self.assertEqual(v.a, -i)

    def test_cycles(self):
        class C:
            def __init__(self, a):
                self.a = a
        refs = []
        for i in range(N):
            v = C(None)
            v.a = v
            refs.append(weakref.ref(v))
            del v
            w = C(i)
            self.assertEqual(w.a, i)
        gc.collect()
        self.assertEqual([r for r in refs if r() is not None], [])

    def test_tracked_by_the_collector(self):
        for cls in (Slotted, Plain):
            for i in range(50):
                cls([], {}, ())
                v = cls([], {}, ())
                self.assertTrue(gc.is_tracked(v))
                self.assertIn(v.x, gc.get_referents(v))

    def test_class_dies(self):
        for slots in (False, True):
            ns = {"__init__": Swapped.__init__}
            if slots:
                ns["__slots__"] = ("first", "second")
            cls = type("Brief", (), ns)
            for i in range(N):
                cls(i, i)
            r = weakref.ref(cls)
            v = cls(1, 2)
            del cls, ns
            gc.collect()
            self.assertEqual((v.first, v.second), (1, 2))
            self.assertIsNotNone(r())
            del v
            gc.collect()
            self.assertIsNone(r())

    def test_class_references(self):
        if not hasattr(sys, "getrefcount"):
            self.skipTest("no getrefcount")

        class P:
            def __init__(self, a):
                self.a = a
        for i in range(N):
            P(i)
        before = sys.getrefcount(P)
        kept = [P(i) for i in range(10)]
        self.assertEqual(sys.getrefcount(P), before + 10)
        del kept
        self.assertEqual(sys.getrefcount(P), before)

    def test_garbage_is_not_listed(self):
        class P:
            def __init__(self, a):
                self.a = a
        for i in range(N):
            P([i])
        live = P([1])
        gc.collect()
        found = [o for o in gc.get_objects() if type(o) is P]
        self.assertEqual(found, [live])


class ClassChanges(unittest.TestCase):
    def make(self, slots=False):
        ns = {}
        if slots:
            ns["__slots__"] = ("a", "b")

        def __init__(self, a, b=5):
            self.a = a
            self.b = b
        ns["__init__"] = __init__
        cls = type("Made", (), ns)
        for i in range(N):
            cls(i)
            cls(i, i)
        return cls

    def test_init_replaced(self):
        for slots in (False, True):
            cls = self.make(slots)

            def init(self, a, b=6):
                self.b = a
                self.a = b
            cls.__init__ = init
            for i in range(N):
                v = cls(i)
                self.assertEqual((v.a, v.b), (6, i))
                v = cls(i, 1)
                self.assertEqual((v.a, v.b), (1, i))

    def test_code_replaced(self):
        for slots in (False, True):
            cls = self.make(slots)

            def other(self, a, b=5):
                self.a = b
                self.b = a
            cls.__init__.__code__ = other.__code__
            for i in range(N):
                v = cls(i, -1)
                self.assertEqual((v.a, v.b), (-1, i))

    def test_defaults_replaced(self):
        for slots in (False, True):
            cls = self.make(slots)
            self.assertEqual(cls(1).b, 5)
            cls.__init__.__defaults__ = (77,)
            self.assertEqual(cls(1).b, 77)
            cls.__init__.__defaults__ = None
            with self.assertRaises(TypeError):
                cls(1)
            self.assertEqual(cls(1, 2).b, 2)

    def test_wrong_arguments(self):
        cls = self.make()
        for _ in range(5):
            with self.assertRaises(TypeError):
                cls()
            with self.assertRaises(TypeError):
                cls(1, 2, 3)
            self.assertEqual(cls(1, 2).a, 1)
            self.assertEqual(cls(b=1, a=2).a, 2)

    def test_new_added(self):
        cls = self.make()
        made = []

        def __new__(c, *args):
            made.append(args)
            return object.__new__(c)
        cls.__new__ = __new__
        v = cls(3, 4)
        self.assertEqual((made, v.a, v.b), ([(3, 4)], 3, 4))

    def test_property_added(self):
        cls = self.make()
        log = []
        cls.a = property(lambda self: "got", lambda self, v: log.append(v))
        for i in range(3):
            v = cls(i)
            self.assertEqual(v.a, "got")
            self.assertEqual(vars(v), {"b": 5})
        self.assertEqual(log, [0, 1, 2])

    def test_setattr_added(self):
        cls = self.make()
        log = []

        def __setattr__(self, name, value):
            log.append(name)
            object.__setattr__(self, name, value)
        cls.__setattr__ = __setattr__
        v = cls(1, 2)
        self.assertEqual((v.a, v.b, log), (1, 2, ["a", "b"]))

    def test_base_changed(self):
        class Base:
            def __init__(self, a):
                self.a = a

        class Sub(Base):
            pass
        for i in range(N):
            self.assertEqual(Sub(i).a, i)

        def init(self, a):
            self.a = a * 2
        Base.__init__ = init
        for i in range(N):
            self.assertEqual(Sub(i).a, 2 * i)
        for i in range(3):
            self.assertIs(type(Sub(1)), Sub)
            self.assertIs(type(Base(1)), Base)

    def test_metaclass_call(self):
        class Meta(type):
            pass

        class M(metaclass=Meta):
            def __init__(self, a):
                self.a = a
        for i in range(N):
            self.assertEqual(M(i).a, i)
        calls = []

        def __call__(cls, *args):
            calls.append(args)
            return type.__call__(cls, *args)
        Meta.__call__ = __call__
        self.assertEqual(M(9).a, 9)
        self.assertEqual(calls, [(9,)])

    def test_instance_class_reassigned(self):
        class A:
            def __init__(self, a):
                self.a = a

        class B:
            def __init__(self, a):
                self.a = a

            def who(self):
                return "B"
        for i in range(N):
            v = A(i)
            v.__class__ = B
            self.assertEqual((v.a, v.who()), (i, "B"))
            del v
            w = A(i)
            self.assertIs(type(w), A)
            self.assertFalse(hasattr(w, "who"))
            w = B(i)
            self.assertIs(type(w), B)

    def test_class_counter(self):
        class Counted:
            made = 0

            def __init__(self, a):
                self.a = a

            def bump(self):
                Counted.made += 1
                return Counted.made
        for i in range(N):
            self.assertEqual(Counted(i).bump(), i + 1)

    def test_optional_argument_both_ways(self):
        for slots in (False, True):
            cls = self.make(slots)
            for i in range(N):
                self.assertEqual((cls(i).b, cls(i, i).b), (5, i))


class Elsewhere(unittest.TestCase):
    def test_copy_and_pickle(self):
        for cls in (Slotted, Plain):
            for i in range(30):
                v = cls(i, [i], None)
                for w in (copy.copy(v), copy.deepcopy(v),
                          pickle.loads(pickle.dumps(v))):
                    self.assertEqual(fields(w), (i, [i], None))

    def test_exception_while_making(self):
        for i in range(N):
            try:
                Plain(1, 2, 1 // (i % 2))
            except ZeroDivisionError:
                self.assertEqual(i % 2, 0)

    def test_threads(self):
        errors = []

        def work(k):
            try:
                for i in range(3000):
                    v = Plain(k, i, [k, i])
                    s = Slotted(k, i, v)
                    if fields(v) != (k, i, [k, i]) or s.z is not v:
                        errors.append((k, i))
            except Exception as e:
                errors.append(e)
        ts = [threading.Thread(target=work, args=(k,)) for k in range(4)]
        for t in ts:
            t.start()
        for t in ts:
            t.join()
        self.assertEqual(errors, [])
        self.assertEqual(fields(Plain(1, 2, 3)), (1, 2, 3))

    def test_recursion_limit(self):
        def down(n):
            Plain(n, n, n)
            return down(n + 1)
        for _ in range(3):
            with self.assertRaises(RecursionError):
                down(0)
        self.assertEqual(fields(Plain(1, 2, 3)), (1, 2, 3))

    def test_trace_sees_init(self):
        def make():
            return Plain(1, 2, 3)
        for _ in range(N):
            make()
        names = []

        def tracer(frame, event, arg):
            if event == "call":
                names.append(frame.f_code.co_name)
            return None
        old = sys.gettrace()
        sys.settrace(tracer)
        try:
            make()
        finally:
            sys.settrace(old)
        self.assertEqual(names[:2], ["make", "__init__"])


if __name__ == "__main__":
    unittest.main()
