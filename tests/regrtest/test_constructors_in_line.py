"""Constructors whose __init__ does more than store its arguments.

Compiled code may run such an __init__ inside the code that calls the class.
The call must still make one new instance each time, return it whatever the
body does, and behave as an ordinary call when the class, its __init__ or the
body's own calls change or fail.
"""

import gc
import sys
import threading
import traceback
import unittest
import weakref

N = 400


class Conv:
    def __init__(self, x, y):
        self.x = float(x)
        self.y = [y]


class Slotted:
    __slots__ = ("x", "y")

    def __init__(self, x, y):
        self.x = x + 1
        self.y = (x, y)


class Dflt:
    def __init__(self, x, y=2, name=None, *, scale=3):
        self.x = x * scale
        self.y = y
        if name is None:
            name = "n" + str(x)
        self.name = name


class Base:
    def __init__(self, x):
        self.x = x


class Sub(Base):
    def __init__(self, x, y):
        super().__init__(x)
        self.y = y + 1


class Vec:
    def __init__(self, x, y):
        self.x = x
        self.y = y
        self.n = x * x + y * y

    def plus(self, other):
        return Vec(self.x + other.x, self.y + other.y)


class Pair:
    def __init__(self, a, b):
        self.a = Vec(a, b)
        self.b = Vec(b, a)


class Tree:
    def __init__(self, depth):
        self.depth = depth
        self.kids = [Tree(depth - 1), Tree(depth - 1)] if depth else []

    def count(self):
        return 1 + sum(k.count() for k in self.kids)


class Early:
    def __init__(self, x):
        self.x = x
        if x % 3 == 0:
            return
        self.y = x * 2


class Empty:
    def __init__(self):
        self.items = []
        self.index = {}
        self.count = 0


class Results(unittest.TestCase):
    def test_fields(self):
        for i in range(N):
            c = Conv(i, "a")
            self.assertEqual((type(c), c.x, c.y), (Conv, float(i), ["a"]))
            s = Slotted(i, 5)
            self.assertEqual((type(s), s.x, s.y), (Slotted, i + 1, (i, 5)))

    def test_all_distinct(self):
        def make(n):
            return [Conv(i, i) for i in range(n)]

        for _ in range(4):
            made = make(N)
            self.assertEqual(len({id(m) for m in made}), N)
            self.assertEqual([m.x for m in made], [float(i) for i in range(N)])
            self.assertEqual([m.y for m in made], [[i] for i in range(N)])
            made[0].y.append(1)
            self.assertEqual(made[1].y, [1])

    def test_defaults(self):
        def plain(i):
            return Dflt(i)

        def one(i):
            return Dflt(i, 7)

        def by_name(i):
            return Dflt(i, name="k", scale=2)

        def swapped(i):
            return Dflt(name="k", x=i)

        def get(d):
            return d.x, d.y, d.name

        for i in range(N):
            self.assertEqual(get(plain(i)), (i * 3, 2, "n%d" % i))
            self.assertEqual(get(one(i)), (i * 3, 7, "n%d" % i))
            self.assertEqual(get(by_name(i)), (i * 2, 2, "k"))
            self.assertEqual(get(swapped(i)), (i * 3, 2, "k"))

    def test_super(self):
        for i in range(N):
            s = Sub(i, i)
            self.assertEqual((s.x, s.y), (i, i + 1))

    def test_nested(self):
        def run(n):
            t = 0
            for i in range(n):
                p = Pair(i, 1)
                t += p.a.n - p.b.n + p.a.x + p.b.x
            return t

        self.assertEqual(run(N), sum(i + 1 for i in range(N)))

    def test_result_used_at_once(self):
        def run(n):
            v = Vec(0, 0)
            one = Vec(1, 2)
            for _ in range(n):
                v = v.plus(one).plus(Vec(-1, -1))
            return v.x, v.y, v.n

        self.assertEqual(run(N), (0, N, N * N))

    def test_discarded(self):
        def run(n):
            for i in range(n):
                Conv(i, i)
                Vec(i, i)
            return n

        self.assertEqual(run(N), N)

    def test_recursive(self):
        for _ in range(20):
            self.assertEqual(Tree(4).count(), 31)

    def test_early_return(self):
        for i in range(N):
            e = Early(i)
            self.assertEqual(vars(e), {"x": i} if i % 3 == 0 else {"x": i, "y": i * 2})

    def test_no_arguments(self):
        for i in range(N):
            e = Empty()
            e.items.append(i)
            e.index[i] = i
            e.count += 1
            self.assertEqual((e.items, e.index, e.count), ([i], {i: i}, 1))

    def test_several_classes_at_one_call(self):
        class A(Base):
            def __init__(self, x):
                self.x = x + 1

        class B(Base):
            def __init__(self, x):
                self.x = [x]

        class C(A):
            pass

        class D(Base):
            def __new__(cls, x):
                return 42

            def __init__(self, x):
                raise AssertionError("not an instance")

        def make(cls, x):
            return cls(x)

        want = {A: lambda i: i + 1, B: lambda i: [i], C: lambda i: i + 1}
        for i in range(N):
            for cls, f in want.items():
                o = make(cls, i)
                self.assertIs(type(o), cls)
                self.assertEqual(o.x, f(i))
            self.assertEqual(make(D, i), 42)
            self.assertEqual(make(str, i), str(i))


class Failures(unittest.TestCase):
    def test_raises(self):
        class Checked:
            def __init__(self, x):
                self.x = x
                self.half = 100 // x

        def run(xs):
            out = []
            for x in xs:
                try:
                    out.append(Checked(x).half)
                except ZeroDivisionError as e:
                    names = [f.name for f in traceback.extract_tb(e.__traceback__)]
                    out.append(names)
            return out

        for _ in range(N):
            self.assertEqual(run([1, 0, 2]), [100, ["run", "__init__"], 50])

    def test_half_made_instance_dies(self):
        class Watched:
            pass

        class Bad:
            def __init__(self, watched, x):
                self.watched = watched
                self.x = [x].index(0)

        def run(w, x):
            try:
                return Bad(w, x)
            except ValueError:
                return None

        for i in range(N):
            w = Watched()
            r = weakref.ref(w)
            b = run(w, i % 2)
            del w
            self.assertEqual(r() is None, b is None)
            del b
            gc.collect(0) if r() is not None else None
            self.assertIsNone(r())

    def test_wrong_arguments(self):
        def run(*args):
            return Conv(*args)

        def two(x, y):
            return Conv(x, y)

        for i in range(N):
            two(i, i)
            with self.assertRaises(TypeError) as cm:
                run(i)
            self.assertIn("missing 1 required positional argument: 'y'", str(cm.exception))
            with self.assertRaises(ValueError):
                two("x", i)

    def test_init_returns_a_value(self):
        class Odd:
            def __init__(self, x):
                self.x = x + 1
                if x == N - 1:
                    return 5

        def make(x):
            return Odd(x)

        for i in range(N - 1):
            self.assertEqual(make(i).x, i + 1)
        with self.assertRaises(TypeError) as cm:
            make(N - 1)
        self.assertIn("__init__() should return None, not 'int'", str(cm.exception))

    def test_deep(self):
        class Chain:
            def __init__(self, n):
                self.n = n
                self.next = Chain(n - 1) if n else None

        for _ in range(30):
            self.assertEqual(Chain(20).next.next.n, 18)
        with self.assertRaises(RecursionError):
            Chain(10**6)
        self.assertEqual(Chain(20).next.next.n, 18)


class SelfEscapes(unittest.TestCase):
    def test_registers_itself(self):
        class Reg:
            made = []

            def __init__(self, x):
                self.made.append(self)
                self.x = x + 1

        def run(n):
            return [Reg(i) for i in range(n)]

        made = run(N)
        self.assertEqual(len(Reg.made), N)
        for a, b in zip(made, Reg.made):
            self.assertIs(a, b)
        Reg.made.clear()

    def test_rebinds_and_deletes_self(self):
        class Rebinds:
            def __init__(self, x):
                self.x = x + 1
                self = None

        class Deletes:
            def __init__(self, x):
                self.x = x + 1
                del self

        for i in range(N):
            for cls in (Rebinds, Deletes):
                o = cls(i)
                self.assertIs(type(o), cls)
                self.assertEqual(o.x, i + 1)

    def test_closure_over_self(self):
        class Closes:
            def __init__(self, x):
                self.x = x + 1
                self.get = lambda: self.x

        for i in range(N):
            c = Closes(i)
            c.x += 1
            self.assertEqual(c.get(), i + 2)

    def test_method_calls(self):
        class Calls:
            def __init__(self, x):
                self.total = 0
                self.add(x)
                self.add(1)

            def add(self, x):
                self.total += x
                return self

        def run(n):
            t = 0
            for i in range(n):
                t += Calls(i).total
            return t

        self.assertEqual(run(N), sum(i + 1 for i in range(N)))

    def test_changes_its_class(self):
        class Other:
            pass

        class Moves:
            def __init__(self, x):
                self.x = x + 1
                if x % 50 == 49:
                    self.__class__ = Other

        def make(x):
            return Moves(x)

        for i in range(N):
            o = make(i)
            self.assertIs(type(o), Other if i % 50 == 49 else Moves)
            self.assertEqual(o.x, i + 1)

    def test_weak_reference_in_init(self):
        class Weak:
            def __init__(self, x):
                self.me = weakref.ref(self)
                self.x = x + 1

        for i in range(N):
            w = Weak(i)
            r = w.me
            self.assertIs(r(), w)
            del w
            self.assertIsNone(r())


class Changes(unittest.TestCase):
    def fresh(self):
        class Thing:
            def __init__(self, x):
                self.x = x + 1

        def make(x):
            return Thing(x)

        for i in range(N):
            self.assertEqual(make(i).x, i + 1)
        return Thing, make

    def test_init_replaced(self):
        Thing, make = self.fresh()

        def init(self, x):
            self.x = x - 1

        Thing.__init__ = init
        for i in range(N):
            self.assertEqual(make(i).x, i - 1)

    def test_code_replaced(self):
        Thing, make = self.fresh()

        def init(self, x):
            self.x = [x]

        Thing.__init__.__code__ = init.__code__
        for i in range(N):
            self.assertEqual(make(i).x, [i])

    def test_defaults_replaced(self):
        class Thing:
            def __init__(self, x=1):
                self.x = x + 1

        def make():
            return Thing()

        for _ in range(N):
            self.assertEqual(make().x, 2)
        Thing.__init__.__defaults__ = (5,)
        for _ in range(N):
            self.assertEqual(make().x, 6)

    def test_new_added(self):
        Thing, make = self.fresh()
        seen = []

        def new(cls, x):
            seen.append(x)
            return object.__new__(cls)

        Thing.__new__ = new
        for i in range(5):
            self.assertEqual(make(i).x, i + 1)
        self.assertEqual(seen, [0, 1, 2, 3, 4])

    def test_del_added(self):
        Thing, make = self.fresh()
        dead = []
        Thing.__del__ = lambda self: dead.append(self.x)
        for i in range(5):
            make(i)
        self.assertEqual(dead, [1, 2, 3, 4, 5])

    def test_setattr_added(self):
        Thing, make = self.fresh()
        stored = []

        def setattr_(self, name, value):
            stored.append((name, value))
            object.__setattr__(self, name, value)

        Thing.__setattr__ = setattr_
        for i in range(3):
            self.assertEqual(make(i).x, i + 1)
        self.assertEqual(stored, [("x", 1), ("x", 2), ("x", 3)])

    def test_metaclass(self):
        calls = []

        class Meta(type):
            pass

        class Thing(metaclass=Meta):
            def __init__(self, x):
                self.x = x + 1

        def make(x):
            return Thing(x)

        for i in range(N):
            self.assertEqual(make(i).x, i + 1)

        def call(cls, *args):
            calls.append(args)
            return type.__call__(cls, *args)

        Meta.__call__ = call
        for i in range(3):
            self.assertEqual(make(i).x, i + 1)
        self.assertEqual(calls, [(0,), (1,), (2,)])

    def test_abstract(self):
        import abc

        class Thing(abc.ABC):
            def __init__(self, x):
                self.x = x + 1

        def make(x):
            return Thing(x)

        for i in range(N):
            self.assertEqual(make(i).x, i + 1)
        Thing.go = abc.abstractmethod(lambda self: None)
        abc.update_abstractmethods(Thing)
        with self.assertRaises(TypeError):
            make(1)

    def test_changes_while_running(self):
        class Thing:
            def __init__(self, x):
                self.x = x + 1
                hook(x)
                self.y = x + 2

        def hook(x):
            if x == 300:
                Thing.__init__ = late

        def late(self, x):
            self.x = self.y = -x

        def run(n):
            out = []
            for i in range(n):
                t = Thing(i)
                out.append((t.x, t.y))
            return out

        want = [(i + 1, i + 2) if i <= 300 else (-i, -i) for i in range(N)]
        self.assertEqual(run(N), want)


class Observed(unittest.TestCase):
    def test_frames(self):
        class Looks:
            def __init__(self, x):
                self.x = x + 1
                f = sys._getframe()
                self.names = f.f_code.co_name, f.f_back.f_code.co_name
                self.local = f.f_locals["self"] is self

        def maker(x):
            return Looks(x)

        for i in range(N):
            o = maker(i)
            self.assertEqual((o.x, o.names, o.local), (i + 1, ("__init__", "maker"), True))

    def test_trace(self):
        def make(x):
            return Conv(x, 1)

        for i in range(N):
            make(i)
        events = []

        def tracer(frame, event, arg):
            if frame.f_code.co_name in ("make", "__init__"):
                events.append((frame.f_code.co_name, event))
            return tracer

        old = sys.gettrace()
        sys.settrace(tracer)
        try:
            make(3)
        finally:
            sys.settrace(old)
        calls = [e for e in events if e[1] in ("call", "return")]
        self.assertEqual(
            calls,
            [("make", "call"), ("__init__", "call"), ("__init__", "return"), ("make", "return")],
        )

    def test_collected(self):
        class Loop:
            def __init__(self, x):
                self.me = self
                self.x = [x]

        def run(n):
            refs = []
            for i in range(n):
                refs.append(weakref.ref(Loop(i)))
            return refs

        refs = run(N)
        gc.collect()
        self.assertEqual([r() for r in refs], [None] * N)

    def test_threads(self):
        errors = []

        def work():
            for i in range(3000):
                c, s = Conv(i, i), Sub(i, i)
                if c.x != i or c.y != [i] or s.y != i + 1:
                    errors.append(i)

        threads = [threading.Thread(target=work) for _ in range(4)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(errors, [])


if __name__ == "__main__":
    unittest.main()
