"""The order in which containers let go of their items: a list and a tuple
release the last first, however the items leave."""

import unittest

ROUNDS = 300
order = []


class Item:
    def __init__(self, key):
        self.key = key

    def __del__(self):
        order.append(self.key)


def three():
    return [Item(1), Item(2), Item(3)]


def clear():
    items = three()
    items.clear()


def dropped_list():
    items = three()


def dropped_tuple():
    items = (Item(1), Item(2), Item(3))


def mixed_tuple():
    items = (0, Item(1), "a", Item(2), None, Item(3), 2.5)


def tuple_of_a_call():
    items = tuple(three())


def whole_slice():
    items = three()
    items[:] = []


def whole_slice_deleted():
    items = three()
    del items[:]


def repeated_never():
    items = three()
    items *= 0


def initialized_again():
    items = three()
    items.__init__()


def replaced_by_a_call():
    items = three()
    items.__setitem__(slice(0, 3), ())


def nested():
    items = (Item(1), (Item(2), Item(3)))


class ReleaseOrderTests(unittest.TestCase):
    def check(self, function, expected):
        for i in range(ROUNDS):
            order.clear()
            function()
            self.assertEqual(order, expected)

    def test_all_at_once(self):
        for function in (clear, dropped_list, dropped_tuple, mixed_tuple,
                         tuple_of_a_call, whole_slice, whole_slice_deleted,
                         repeated_never, initialized_again,
                         replaced_by_a_call):
            with self.subTest(function.__name__):
                self.check(function, [3, 2, 1])

    def test_nested(self):
        self.check(nested, [3, 2, 1])

    def test_part_of_a_list(self):
        def replaced():
            items = three()
            items[0:2] = [0]
            order.append("-")

        def same_length():
            items = three()
            items[1:] = [0, 0]
            order.append("-")

        self.check(replaced, [2, 1, "-", 3])
        self.check(same_length, [3, 2, "-", 1])

    def test_a_shared_item_stays(self):
        kept = Item("kept")

        def function():
            items = (Item(1), kept, Item(2))

        self.check(function, [2, 1])


if __name__ == "__main__":
    unittest.main()
