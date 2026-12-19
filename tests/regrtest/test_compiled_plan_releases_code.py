"""A callback's code object dies with its function, however hot it ran.

A function that native code calls often enough (`max(xs, key=f)`, `map`,
`len(obj)`) has its frameless plan compiled. The compiled plan belongs to
the code object and must not hold a counted reference back to it, or the
two keep each other alive after the last function over that code is gone.
"""

import gc
import unittest
import weakref

CALLS = 30_000


def make(source, name):
    namespace = {}
    exec(source, namespace)
    return namespace[name]


class CodeIsCollected(unittest.TestCase):
    def check(self, f, drive):
        code = weakref.ref(f.__code__)
        func = weakref.ref(f)
        drive(f)
        self.assertIsNotNone(code())
        del f
        for _ in range(3):
            gc.collect()
        self.assertIsNone(func())
        self.assertIsNone(code())

    def test_a_key_function(self):
        xs = list(range(20))

        def drive(f):
            for _ in range(CALLS // 20):
                self.assertEqual(max(xs, key=f), 12)

        self.check(make("def key(v):\n    return (v * 3 + 1) % 19\n", "key"), drive)

    def test_a_mapped_function(self):
        xs = list(range(20))

        def drive(f):
            for _ in range(CALLS // 20):
                self.assertEqual(sum(map(f, xs)), 210)

        self.check(make("def step(v):\n    return v + 1\n", "step"), drive)

    def test_a_method_reached_through_len(self):
        source = (
            "class Box:\n"
            "    def __init__(self):\n"
            "        self.items = [1, 2, 3]\n"
            "    def __len__(self):\n"
            "        return len(self.items)\n"
        )
        cls = make(source, "Box")
        box = cls()
        code = weakref.ref(cls.__len__.__code__)
        for _ in range(CALLS):
            self.assertEqual(len(box), 3)
        del box, cls
        for _ in range(3):
            gc.collect()
        self.assertIsNone(code())

    def test_a_callback_that_calls_a_helper(self):
        namespace = {}
        exec(
            "def helper(v):\n    return v * 2\n"
            "def key(v):\n    return helper(v) % 7\n",
            namespace,
        )
        codes = [weakref.ref(namespace[n].__code__) for n in ("helper", "key")]
        xs = list(range(20))
        for _ in range(CALLS // 20):
            self.assertEqual(min(xs, key=namespace["key"]), 0)
        namespace.clear()
        for _ in range(3):
            gc.collect()
        self.assertEqual([c() for c in codes], [None, None])


if __name__ == "__main__":
    unittest.main()
