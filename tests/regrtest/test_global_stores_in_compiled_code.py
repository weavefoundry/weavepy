"""`STORE_GLOBAL` runs in compiled code.

A function that rebinds a module global (`global n; n += 1`) used to leave
its native code at every store. These tests pin what the store must still
do from there: every reader sees the new value at once, a new name is
bound, the displaced value is released on time, and the store goes to the
running function's own globals, whichever dictionary that is.
"""

import sys
import types
import unittest

N = 5000

counter = 0
total = 0.0
label = "start"
flag = None
held = None
events = []


def bump():
    global counter
    counter += 1


def bump_by(k):
    global counter, total
    counter += k
    total += k / 2


def read_counter():
    return counter


def relabel(i):
    global label
    label = "n%d" % (i & 7)
    return label


def set_flag(v):
    global flag
    flag = v


def hold(v):
    global held
    held = v


class Tracked:
    def __init__(self, tag):
        self.tag = tag

    def __del__(self):
        events.append(self.tag)


class GlobalStores(unittest.TestCase):
    def setUp(self):
        global counter, total, label, flag, held
        counter, total, label, flag, held = 0, 0.0, "start", None, None
        events.clear()

    def test_counter_in_a_hot_loop(self):
        for _ in range(N):
            bump()
        self.assertEqual(counter, N)
        self.assertEqual(read_counter(), N)
        self.assertEqual(sys.modules[__name__].counter, N)

    def test_readers_see_each_store(self):
        seen = []
        for i in range(N):
            bump_by(2)
            if i % 1000 == 0:
                seen.append((read_counter(), counter, total))
        self.assertEqual(seen, [(2 * i + 2, 2 * i + 2, float(i + 1)) for i in range(0, N, 1000)])

    def test_strings_none_and_objects(self):
        for i in range(N):
            got = relabel(i)
            set_flag(None if i & 1 else i)
        self.assertEqual((got, label, flag), ("n%d" % ((N - 1) & 7),) * 2 + (None,))
        set_flag([1, 2])
        self.assertEqual(flag, [1, 2])

    def test_displaced_values_are_released_on_time(self):
        for i in range(50):
            hold(Tracked(i))
            self.assertEqual(events, list(range(i)))
        hold(None)
        self.assertEqual(events, list(range(50)))

    def test_new_names_are_bound(self):
        def make(i):
            global fresh_name_a, fresh_name_b
            fresh_name_a = i
            if i == N - 1:
                fresh_name_b = "late"

        g = globals()
        g.pop("fresh_name_a", None)
        g.pop("fresh_name_b", None)
        for i in range(N):
            make(i)
        self.assertEqual((g["fresh_name_a"], g["fresh_name_b"]), (N - 1, "late"))
        del g["fresh_name_a"], g["fresh_name_b"]

    def test_delete_then_store_again(self):
        def cycle(i):
            global temp_name
            temp_name = i
            v = temp_name
            del temp_name
            return v

        self.assertEqual(sum(cycle(i) for i in range(N)), sum(range(N)))
        self.assertNotIn("temp_name", globals())

    def test_shadowing_a_builtin_and_back(self):
        def shadow(v):
            global len
            len = v

        def measure(xs):
            return len(xs)

        for _ in range(200):
            self.assertEqual(measure([1, 2, 3]), 3)
        shadow(lambda xs: "shadowed")
        self.assertEqual(measure([1, 2, 3]), "shadowed")
        del globals()["len"]
        self.assertEqual(measure([1, 2, 3]), 3)

    def test_one_code_object_two_globals(self):
        def body():
            global hits
            hits = hits + 1
            return hits

        first, second = {"hits": 0}, {"hits": 100}
        f = types.FunctionType(body.__code__, first)
        g = types.FunctionType(body.__code__, second)
        for _ in range(N):
            f()
            g()
        self.assertEqual((first["hits"], second["hits"]), (N, 100 + N))
        self.assertNotIn("hits", globals())

    def test_exec_with_its_own_globals(self):
        source = "def tick():\n    global n\n    n += 1\n\nfor _ in range(%d):\n    tick()\n" % N
        plain = {"n": 0}
        exec(source, plain)
        self.assertEqual(plain["n"], N)

        class Recording(dict):
            stored = []

            def __setitem__(self, key, value):
                Recording.stored.append(key)
                dict.__setitem__(self, key, value)

        recording = Recording(n=5)
        exec(source, recording)
        self.assertEqual(dict.__getitem__(recording, "n"), N + 5)
        # (A function's global store goes to the dict itself; the module
        # level's name stores go through the mapping.)
        self.assertNotIn("n", Recording.stored)
        self.assertIn("tick", Recording.stored)

    def test_generators_and_nested_functions(self):
        def gen(n):
            global counter
            for i in range(n):
                counter += 1
                yield counter

        def outer(n):
            def inner():
                global counter
                counter += 10
                return counter

            return [inner() for _ in range(n)]

        self.assertEqual(list(gen(5)), [1, 2, 3, 4, 5])
        self.assertEqual(outer(3), [15, 25, 35])
        self.assertEqual(sum(1 for _ in gen(N)), N)
        self.assertEqual(counter, 35 + N)

    def test_recursive_stores(self):
        def descend(n):
            global counter
            counter += 1
            if n:
                descend(n - 1)
            counter += 1

        for _ in range(200):
            descend(20)
        self.assertEqual(counter, 200 * 42)

    def test_store_of_the_value_being_read(self):
        def swap():
            global label, flag
            label, flag = flag, label

        set_flag("other")
        for _ in range(N + 1):
            swap()
        self.assertEqual((label, flag), ("other", "start"))


if __name__ == "__main__":
    unittest.main()
