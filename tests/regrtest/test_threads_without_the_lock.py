"""What threads compute without the interpreter's lock (`-X gil=0`).

Every case runs in a process of its own, where one thread's answers are
compared with those of threads that run the same code beside others that
change what it reads: globals, classes, functions' code, instances, lists,
and cells.
"""

import os
import subprocess
import sys
import textwrap
import unittest

HELPERS = """
import threading
def beside(work, change=None, threads=3, rounds=3):
    # The answers of `threads` threads that run `work`, beside one that runs
    # `change` until they are done.
    out, errors, over = [], [], threading.Event()
    def run():
        try:
            for _ in range(rounds):
                out.append(work())
        except BaseException as e:
            errors.append(repr(e))
    def other():
        i = 0
        try:
            while not over.is_set():
                change(i)
                i += 1
        except BaseException as e:
            errors.append(repr(e))
    ts = [threading.Thread(target=run) for _ in range(threads)]
    o = threading.Thread(target=other) if change else None
    if o:
        o.start()
    for t in ts:
        t.start()
    for t in ts:
        t.join()
    over.set()
    if o:
        o.join()
    assert not errors, errors
    assert len(out) == threads * rounds
    return out
"""


def run(code):
    argv = [sys.executable]
    if sys.implementation.name == "weavepy":
        argv += ["-X", "gil=0"]
    env = dict(os.environ)
    env.pop("PYTHON_GIL", None)
    return subprocess.run(
        argv + ["-c", HELPERS + textwrap.dedent(code)],
        capture_output=True, text=True, env=env, timeout=240)


class ThreadsWithoutTheLock(unittest.TestCase):
    def check(self, code):
        done = run(code)
        self.assertEqual((done.returncode, done.stdout.split()), (0, ["ok"]),
                         done.stdout + done.stderr)

    def test_arithmetic_and_branches(self):
        self.check("""
        def work():
            total, x, flips = 0, 0.5, 0
            for i in range(-300, 3000):
                total += i * 3 - (i >> 1) + (i // 7) + (i % 7) + (i ^ 5)
                if i % 3 == 0 and not i & 1 or i > 2990:
                    x = x * 1.01 + i / 3
                elif i is None or x != x:
                    flips -= 1
                else:
                    flips += 1 << (i & 7)
                while total > 10 ** 9:
                    total -= 10 ** 9
            big = 1
            for i in range(1, 60):
                big *= i
            return total, x, flips, big, -7 // 2, -7 % 3, 2 ** 70 >> 3
        one = work()
        assert all(got == one for got in beside(work))
        print("ok")
        """)

    def test_calls(self):
        self.check("""
        def fib(n):
            return n if n < 2 else fib(n - 1) + fib(n - 2)
        def many(a, b=2, *rest, k=3, **more):
            return a + b + sum(rest) + k + len(more)
        def outer(n):
            def inner(m):
                nonlocal n
                n += m
                return n
            return inner(1) + inner(2)
        def catches(n):
            try:
                if n % 3 == 0:
                    raise ValueError(n)
                return n
            except ValueError as e:
                return -e.args[0]
            finally:
                n = None
        def deep(n):
            return 0 if n == 0 else 1 + deep(n - 1)
        def squares(n):
            for i in range(n):
                yield i * i
        def work():
            out = [fib(12), many(1), many(1, 5, 6, 7), many(1, k=9, z=1),
                   outer(5), sum(catches(i) for i in range(200)), deep(300),
                   sum(squares(100))]
            try:
                deep(10 ** 6)
            except RecursionError:
                out.append("deep")
            return out
        one = work()
        assert all(got == one for got in beside(work)), one
        print("ok")
        """)

    def test_a_global_that_changes(self):
        self.check("""
        limit = 0
        def low(): return ("low", "low")
        def high(): return ("high", "high")
        pick = low
        def change(i):
            global pick, limit
            limit = i
            pick = high if i & 1 else low
            globals()["extra%d" % (i % 5)] = i
        def work():
            seen, last = set(), -1
            for _ in range(4000):
                a, b = pick()
                assert a == b
                seen.add(a)
                now = limit
                assert now >= last, (now, last)
                last = now
                assert len("abc") == 3
            return seen <= {"low", "high"}
        assert all(beside(work, change))
        pick = low
        assert pick()[0] == "low"
        print("ok")
        """)

    def test_a_builtin_that_a_global_hides(self):
        self.check("""
        def size(x):
            return len(x)
        def work():
            return [size("ab") for _ in range(500)][-1]
        hidden = threading.Event()
        shown = threading.Event()
        out = []
        def run():
            out.append(work())
            shown.set()
            hidden.wait()
            out.append(work())
        t = threading.Thread(target=run)
        t.start()
        shown.wait()
        len = lambda x: 77
        hidden.set()
        t.join()
        assert out == [2, 77], out
        print("ok")
        """)

    def test_names_of_code_that_comes_and_goes(self):
        self.check("""
        names = ["n%d" % i for i in range(40)]
        for i, n in enumerate(names):
            globals()[n] = i
        def work():
            for _ in range(6):
                for i, n in enumerate(names):
                    assert eval(n) == i
                    assert eval("[%s for _ in (1, 2)]" % n) == [i, i]
            return True
        assert all(beside(work))
        print("ok")
        """)

    def test_a_class_that_changes(self):
        self.check("""
        class P:
            kind = "p"
            def __init__(self, x):
                self.x = x
            def get(self):
                return ("a", self.x)
        def a(self): return ("a", self.x)
        def b(self): return ("b", self.x)
        class Q(P):
            kind = "q"
        class S:
            __slots__ = "x", "y"
            def __init__(self, x):
                self.x = x
        def change(i):
            P.get = b if i & 1 else a
            P.kind = i
        def work():
            p, q, s = P(1), Q(2), S(3)
            seen, last = set(), -1
            for i in range(3000):
                name, x = p.get()
                assert x == 1
                seen.add(name)
                assert q.get()[1] == 2
                assert q.kind == "q"
                assert s.x == 3
                now = p.kind
                if now != "p":
                    assert now >= last
                    last = now
            p.get = lambda: 5
            assert p.get() == 5
            return seen <= {"a", "b"}
        assert all(beside(work, change))
        P.get = lambda self: "last"
        assert [P(1).get() for _ in range(50)] == ["last"] * 50
        print("ok")
        """)

    def test_an_object_that_changes_its_class(self):
        self.check("""
        class A:
            def name(self): return "A"
        class B:
            def name(self): return "B"
        shared = A()
        shared.v = 1
        def change(i):
            shared.__class__ = B if i & 1 else A
            if i % 50 == 0:
                # Classes that nothing else holds.
                shared.__class__ = type("T", (A,), {})
        def work():
            for _ in range(4000):
                assert shared.name() in "AB"
                assert shared.v == 1
            return True
        assert all(beside(work, change))
        print("ok")
        """)

    def test_a_function_that_changes_its_code(self):
        self.check("""
        def f(x): return x + 1
        def change(i):
            env = {}
            exec("def g(x): return x + %d" % (i % 2 + 1), env)
            f.__code__ = env["g"].__code__
        def work():
            for i in range(4000):
                assert f(i) - i in (1, 2)
            return True
        assert all(beside(work, change))
        print("ok")
        """)

    def test_attributes_of_a_shared_object(self):
        self.check("""
        class Box: pass
        box = Box()
        box.a = box.b = box.c = "0"
        def change(i):
            box.b = str(i)
            if i % 3 == 0:
                del box.a
                box.a = "a%d" % i
            setattr(box, "n%d" % (i % 20), [i])
        def work():
            for i in range(3000):
                assert box.b.isdigit()
                box.c = str(i)
                assert box.c.isdigit()
                try:
                    assert box.a[0] in "a0"
                except AttributeError:
                    pass
            return True
        assert all(beside(work, change))
        print("ok")
        """)

    def test_a_list_that_changes(self):
        self.check("""
        shared = [str(i) for i in range(50)]
        def change(i):
            shared.append(str(i))
            shared[i % 20] = "x%d" % i
            del shared[30:]
            shared.extend(str(k) for k in range(20))
        def work():
            for i in range(300):
                for s in shared:
                    assert type(s) is str
                assert type(shared[i % 20]) is str
                assert type(shared[-1]) is str
            mine = []
            for i in range(500):
                mine.append(i)
            assert [m * 2 for m in mine] == list(range(0, 1000, 2))
            return mine[-1], mine[0]
        assert set(beside(work, change)) == {(499, 0)}
        print("ok")
        """)

    def test_a_shared_iterator_gives_each_item_once(self):
        self.check("""
        for make in (lambda: iter(range(6000)),
                     lambda: iter(list(range(6000))),
                     lambda: iter(tuple(range(6000)))):
            it = make()
            def work():
                got = []
                for x in it:
                    got.append(x)
                return got
            out = beside(work, rounds=1, threads=4)
            assert sorted(sum(out, [])) == list(range(6000))
        print("ok")
        """)

    def test_a_shared_cell(self):
        self.check("""
        def make():
            n = ["0"]
            def read():
                return n[0]
            def write(v):
                nonlocal n
                n = [str(v)]
            return read, write
        read, write = make()
        def work():
            for _ in range(5000):
                assert read().isdigit()
            return True
        assert all(beside(work, write))
        print("ok")
        """)

    def test_counts_that_come_back(self):
        # Every object that threads made and passed around is freed.
        self.check("""
        import gc, sys, weakref
        class Node:
            def __init__(self, next=None):
                self.next = next
            def length(self):
                n, at = 0, self
                while at is not None:
                    n += 1
                    at = at.next
                return n
        kept = Node()
        text = "".join(["te", "xt"])
        before = sys.getrefcount(text)
        def work():
            refs = []
            for i in range(200):
                top = None
                for _ in range(10):
                    top = Node(top)
                assert top.length() == 10
                same = [text, text, top]
                kept.next = top
                refs.append(weakref.ref(top))
                del same
            return refs
        out = beside(work)
        kept.next = None
        gc.collect()
        assert not [r for refs in out for r in refs if r() is not None]
        assert sys.getrefcount(text) == before
        print("ok")
        """)

    def test_finalizers_run_as_threads_drop_things(self):
        self.check("""
        import gc
        # (A collection in another thread may hold what this one drops.)
        gc.disable()
        done = []
        class F:
            def __init__(self, i):
                self.i = i
            def __del__(self):
                done.append(self.i)
        def work():
            for i in range(300):
                f = F(i)
                n = len(done)
                f = None
                assert len(done) > n
            return True
        assert all(beside(work))
        assert len(done) == 3 * 3 * 300, len(done)
        assert sum(done) == 9 * sum(range(300))
        print("ok")
        """)

    def test_attributes_that_classes_get_in_threads(self):
        # The names of a class's instances, given by several threads at once
        # and in different orders.
        self.check("""
        for turn in range(40):
            class P:
                def __init__(self, a, b, flip):
                    if flip:
                        self.b = b
                        self.a = a
                    else:
                        self.a = a
                        self.b = b
                    setattr(self, "only%d" % (a % 3), a)
                def sum(self):
                    return self.a + self.b
            class S:
                __slots__ = ("x", "y")
                def __init__(self, x, y=7):
                    self.y = y
                    self.x = x
            at = iter(range(100))
            start = threading.Barrier(3)
            def work():
                start.wait()
                flip = next(at) & 1
                made = [P(i, 2 * i, flip) for i in range(30)]
                for i, p in enumerate(made):
                    assert p.sum() == 3 * i
                    want = {"a": i, "b": 2 * i, "only%d" % (i % 3): i}
                    assert p.__dict__ == want, (p.__dict__, want)
                    assert list(vars(p))[0] == ("b" if flip else "a")
                    del p.a
                    assert sorted(vars(p)) == ["b", "only%d" % (i % 3)]
                    s = S(i)
                    assert (s.x, s.y) == (i, 7)
                return True
            assert all(beside(work, rounds=1))
        print("ok")
        """)

    def test_a_dict_asked_for_as_attributes_come(self):
        self.check("""
        class Box: pass
        box = [Box()]
        names = ["n%d" % i for i in range(12)]
        seen = []
        def change(i):
            b = box[0]
            d = b.__dict__
            seen.append((b, d))
            if len(seen) > 50:
                del seen[:]
        def work():
            for turn in range(300):
                mine = Box()
                box[0] = mine
                for i, n in enumerate(names):
                    setattr(mine, n, i)
                mine.last = turn
                mine.more = turn
                assert mine.last == mine.more == turn
                assert len(vars(mine)) == len(names) + 2
                assert vars(mine)["last"] == turn
                assert [getattr(mine, n) for n in names] == list(range(12))
            return True
        assert all(beside(work, change))
        print("ok")
        """)

    def test_shared_dicts_and_sets(self):
        self.check("""
        counts, known = {}, set(range(50))
        words = ["w%d" % i for i in range(50)]
        for w in words:
            counts[w] = "0"
        pair = ("a", "b")
        def change(i):
            counts[words[i % 50]] = str(i)
            counts["new%d" % (i % 300)] = str(i)
            counts.pop("new%d" % ((i * 7) % 300), None)
            known.add(1000 + i % 300)
            known.discard(1000 + (i * 7) % 300)
        def work():
            mine = {}
            for i in range(3000):
                w = words[i % 50]
                assert counts[w].isdigit()
                assert w in counts and "nope" not in counts
                assert i % 50 in known and -1 not in known
                mine[i % 10] = mine.get(i % 10, 0) + 1
                mine["k"] = [i]
                assert mine["k"][0] == i
                a, b = pair
                x, y, z = (a, b, i)
                assert (x, y, z) == ("a", "b", i)
                counts[w] = str(i)
            try:
                mine["absent"]
            except KeyError as e:
                assert e.args == ("absent",)
            return sorted(mine.items(), key=str)[:3]
        one = work()
        assert all(got == one for got in beside(work, change))
        print("ok")
        """)

    def test_generators(self):
        self.check("""
        def count(n):
            total = 0
            for i in range(n):
                got = yield i
                if got:
                    total += got
            return total
        def relay(n):
            return (yield from count(n))
        def raises(n):
            try:
                yield 1
                yield n // 0
            finally:
                yield "last"
        def nest(n):
            if n:
                yield n
                yield from nest(n - 1)
        def work():
            out = [sum(x * 2 for x in range(500)),
                   [x for x in count(100) if x % 3],
                   {k: v for k, v in zip("abc", count(5))},
                   sorted(relay(20), key=lambda v: -v)[:3],
                   any(x > 50 for x in count(100)),
                   max((x % 17 for x in count(100)), default=None),
                   list(nest(20))]
            g = count(5)
            next(g)
            for i in range(4):
                g.send(i)
            try:
                g.send(9)
            except StopIteration as e:
                out.append(e.value)
            g, got = raises(3), []
            try:
                for x in g:
                    got.append(x)
            except ZeroDivisionError:
                got.append("zero")
            return out, got
        one = work()
        assert one[0][-1] == 15 and one[1] == [1, "last", "zero"], one
        assert all(got == one for got in beside(work))
        one_by_all = count(4000)
        def take():
            got = []
            while True:
                try:
                    for x in one_by_all:
                        got.append(x)
                    return got
                except ValueError as e:
                    assert "already executing" in str(e)
        out = beside(take, rounds=1)
        assert sorted(sum(out, [])) == list(range(4000))
        print("ok")
        """)

    def test_what_is_used_all_the_time(self):
        # Long enough for a site to treat its function as one that stays,
        # and then the function, its class, and its module's name change.
        self.check("""
        import gc, weakref
        def step(x): return x + 1
        class P:
            base = 10
            def __init__(self, x): self.x = x
            def get(self): return self.x + self.base
        def work():
            n = t = 0
            for i in range(9000):
                n = step(n)
                t += P(i).get()
            return n, t
        one = (9000, sum(range(9000)) + 90000)
        assert all(got == one for got in beside(work, rounds=2))
        def step(x): return x + 2
        P.base = 0
        assert all(got == (18000, sum(range(9000)))
                   for got in beside(work, rounds=2))
        step.__code__ = (lambda x: x + 3).__code__
        P.get = lambda self: 1
        assert all(got == (27000, 9000) for got in beside(work, rounds=2))
        kept = [P(i) for i in range(5)]
        refs = [weakref.ref(p) for p in kept]
        del kept
        gc.collect()
        assert [r() for r in refs] == [None] * 5
        print("ok")
        """)

    def test_a_flag_that_ends_a_loop(self):
        # Nothing but the value changes, once, while the loop runs.
        self.check("""
        import time, types
        going = 1
        box = types.ModuleType("box")
        box.going = True
        class Flags:
            going = [1]
        flags = Flags()
        flags.going = 1.5
        def by_name():
            n = 0
            while going:
                n += 1
            return n
        def by_module():
            n = 0
            while box.going:
                n += 1
            return n
        def by_class():
            n = 0
            while Flags.going:
                n += 1
            return n
        def by_object():
            n = 0
            while flags.going:
                n += 1
            return n
        out = []
        ts = [threading.Thread(target=lambda f=f: out.append(f()), daemon=True)
              for f in (by_name, by_module, by_class, by_object)]
        for t in ts:
            t.start()
        time.sleep(0.2)
        going = 0
        box.going = False
        Flags.going = []
        flags.going = 0.0
        for t in ts:
            t.join(30)
        assert len(out) == 4, [t.is_alive() for t in ts]
        def setter():
            global going
            going = 0
        def waits():
            n = 0
            while going:
                n += 1
            return True
        for how in (setter, lambda: globals().__setitem__("going", 0),
                    lambda: globals().update(going=0),
                    lambda: exec("going = 0", globals()),
                    lambda: globals().pop("going")):
            going = 1
            t = threading.Thread(target=waits, daemon=True)
            t.start()
            time.sleep(0.05)
            how()
            t.join(30)
            assert not t.is_alive()
        print("ok")
        """)

    def test_collections_beside_other_threads(self):
        # An object that one thread takes out of a list while another looks
        # for garbage is no garbage.
        self.check("""
        import gc
        gc.set_threshold(200, 5, 5)
        class Node:
            def __init__(self, v):
                self.v = v
                self.me = [self]
                self.d = {"v": v, "me": self}
            def whole(self):
                return self.me[0] is self and self.d["me"] is self and (
                    self.d["v"] == self.v)
        slots = [[Node(i)] for i in range(32)]
        def work():
            n = threading.get_ident() % 1000
            held = [Node(i) for i in range(4)]
            for i in range(6000):
                n = (n * 1103515245 + 12345) % 2147483648
                try:
                    x = slots[(n >> 8) % 32].pop()
                except IndexError:
                    x = Node(i)
                made = [[], [1], {}, (x,), {"x": x}]
                assert x.whole()
                del made
                slots[(n >> 16) % 32].append(x)
                x = None
                if i % 2000 == 0:
                    gc.collect()
            assert all(h.whole() for h in held)
            return True
        assert all(beside(work, rounds=1))
        assert all(x.whole() for s in slots for x in s)
        import weakref
        seen = weakref.ref(slots[0][0]) if slots[0] else None
        del slots
        gc.collect()
        assert seen is None or seen() is None
        print("ok")
        """)

    def test_calls_of_built_ins(self):
        self.check("""
        class Loud:
            def __init__(self, v):
                self.v = v
            def __str__(self):
                if self.v % 7 == 0:
                    raise ValueError(self.v)
                return "loud %d" % self.v
            def __len__(self):
                return self.v
            def __iter__(self):
                return iter(range(self.v))
            def __hash__(self):
                return self.v % 3
            def __eq__(self, other):
                return isinstance(other, Loud) and other.v == self.v
        class Meta(type):
            def __instancecheck__(cls, x):
                return x == 5
        class Odd(metaclass=Meta):
            pass
        def work():
            raised = 0
            for i in range(3000):
                assert ",".join([str(i), "a"]).split(",") == [str(i), "a"]
                x = Loud(i % 50)
                try:
                    text = str(x)
                except ValueError as e:
                    raised += 1
                    assert e.args == (x.v,)
                else:
                    assert text == "loud %d" % x.v
                assert len(x) == x.v
                assert list(x) == [j for j in range(x.v)]
                assert int("12") + int(2.5) + len([1, 2]) == 16
                assert type(x) is Loud and type(i) is int
                assert isinstance(x, Loud) and not isinstance(x, (int, str))
                assert isinstance(5, Odd) and not isinstance(6, Odd)
                s = set()
                s.add(i); s.add(x); s.add(Loud(x.v)); s.add(i)
                assert len(s) == 2
                s.discard(i)
                d = {x: 1, "k": 2}
                assert d.get(Loud(x.v)) == 1 and d.get("k") == 2
                assert d.get("none", 7) == 7
                for bad in (lambda: int("x"), lambda: ",".join([1]),
                            lambda: len(5), lambda: list(5),
                            lambda: isinstance(1, 1)):
                    try:
                        bad()
                    except (ValueError, TypeError):
                        pass
                    else:
                        raise AssertionError(bad)
            return raised
        assert set(beside(work)) == {480}, beside(work)
        print("ok")
        """)

    def test_what_the_collector_says_of_objects(self):
        self.check("""
        import gc, time, weakref
        class Node:
            def __init__(self):
                self.me = self
        def work():
            x = Node(); l = [x]; d = {"x": x}; f = lambda: l
            n = [1, 2]; g = (i for i in l)
            for o in (x, l, d, f, g):
                assert gc.is_tracked(o), o
            assert any(o is l for o in gc.get_objects())
            assert any(o is l for o in gc.get_referrers(x))
            assert any(o is x for o in gc.get_referents(l))
            n.append(n)
            seen = weakref.ref(x)
            del x, l, d, f, g, o
            # (Another thread may be at it, or have them in a list.)
            for _ in range(500):
                gc.collect()
                if seen() is None:
                    return True
                time.sleep(0.01)
            return False
        assert all(beside(work))
        print("ok")
        """)

    @unittest.skipUnless(hasattr(os, "fork"), "needs fork")
    def test_a_fork_beside_threads(self):
        self.check("""
        import gc, os, warnings
        warnings.simplefilter("ignore")
        class Node:
            def __init__(self, n):
                self.n = [n, self]
        going = [1]
        def busy():
            held = []
            while going:
                held = [Node(i) for i in range(50)] + held[:200]
        ts = [threading.Thread(target=busy) for _ in range(3)]
        for t in ts:
            t.start()
        try:
            for _ in range(10):
                pid = os.fork()
                if pid == 0:
                    try:
                        made = [Node(i) for i in range(2000)]
                        gc.collect()
                        assert all(x.n[1] is x for x in made)
                        t = threading.Thread(target=made.clear)
                        t.start(); t.join()
                        os._exit(0 if not made else 3)
                    except BaseException:
                        os._exit(4)
                assert os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]) == 0
        finally:
            going.clear()
            for t in ts:
                t.join()
        print("ok")
        """)

    def test_a_trace_function_sees_the_lines(self):
        self.check("""
        import sys
        def traced(n):
            total = 0
            for i in range(n):
                total += i
            return total
        def work():
            lines = []
            def trace(frame, event, arg):
                if frame.f_code is traced.__code__:
                    lines.append((event, frame.f_lineno - frame.f_code.co_firstlineno))
                    return trace
            sys.settrace(trace)
            try:
                traced(3)
            finally:
                sys.settrace(None)
            assert traced(50) == 1225
            return lines
        one = work()
        assert one[0] == ("call", 0) and one[-1][0] == "return", one
        assert all(got == one for got in beside(work))
        print("ok")
        """)


if __name__ == "__main__":
    unittest.main()
