"""A hot loop that reads an attribute holding an object whose class
defines `__del__` keeps running (tier 2 can't pin such a value: it hands
the read back to the interpreter), and the object still dies, and its
finalizer still runs, the moment its last reference goes."""

import unittest

N = 60000
LOG = []


class Finalized:
    def __init__(self, name="f"):
        self.name = name

    def __del__(self):
        LOG.append(self.name)


class Holder:
    shared = Finalized("shared")

    def __init__(self):
        self.own = Finalized("own")
        self.plain = [1, 2]

    @property
    def via_property(self):
        return self.own

    def via_method(self):
        return self.own


H = Holder()


def read_class_attribute(n):
    c = 0
    for _ in range(n):
        x = H.shared
        c += x is not None
    return c


def read_instance_attribute(n):
    c = 0
    for _ in range(n):
        x = H.own
        c += x is not None
    return c


def read_property(n):
    c = 0
    for _ in range(n):
        x = H.via_property
        c += x is not None
    return c


def read_through_method(n):
    c = 0
    for _ in range(n):
        x = H.via_method()
        c += x.name == "own"
    return c


def read_field_of_value(n):
    c = 0
    for _ in range(n):
        c += len(H.own.name) + len(H.plain)
    return c


def make_and_drop(n):
    made = 0
    for i in range(n):
        h = Holder()
        made += h.own.name == "own"
    return made


class Reads(unittest.TestCase):
    def test_loops_run_to_completion(self):
        for f, want in (
            (read_class_attribute, N),
            (read_instance_attribute, N),
            (read_property, N),
            (read_through_method, N),
            (read_field_of_value, 5 * N),
        ):
            for _ in range(4):
                self.assertEqual(f(N), want, f.__name__)

    def test_values_outlive_the_loops(self):
        del LOG[:]
        for _ in range(4):
            read_instance_attribute(N)
            read_property(N)
        self.assertEqual(LOG, [])
        self.assertEqual((H.own.name, Holder.shared.name), ("own", "shared"))

    def test_each_value_is_finalized_once_and_promptly(self):
        del LOG[:]
        for _ in range(3):
            self.assertEqual(make_and_drop(2000), 2000)
        self.assertEqual(LOG, ["own"] * 6000)

    def test_replaced_value_dies_at_the_store(self):
        h = Holder()
        for _ in range(4):
            read_instance_attribute(N)
        del LOG[:]
        counts = []
        for i in range(200):
            h.own = Finalized(i)
            counts.append(len(LOG))
            x = h.own
            y = h.via_property
            self.assertIs(x, y)
            x = y = None
        self.assertEqual(counts, list(range(1, 201)))
        self.assertEqual(LOG[0], "own")
        self.assertEqual(LOG[1:], list(range(199)))


if __name__ == "__main__":
    unittest.main()
