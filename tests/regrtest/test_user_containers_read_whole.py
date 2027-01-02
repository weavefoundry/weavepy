"""`UserList`, `UserDict`, wrappers of their kind and `OrderedDict`, read
whole by built-ins and by `**`; subclasses that change what a read gives."""

import unittest
from collections import OrderedDict, UserDict, UserList

ROUNDS = 400


def whole(x):
    return (list(x), tuple(x), sorted(x), set(x), [*x],
            list(reversed(list(x))))


def kw(**k):
    return k


class Table:
    def __init__(self, **k):
        self.d = k

    def __iter__(self):
        return iter(self.d)

    def __len__(self):
        return len(self.d)


class Members(Table):
    def __init__(self, *v):
        self.d = set(v)


class Loud(UserList):
    def __getitem__(self, i):
        return super().__getitem__(i) * 10


class Ends(UserList):
    def __iter__(self):
        return iter("ab")


class Lazy(UserList):
    log = []

    def __len__(self):
        self.log.append("len")
        return len(self.data)


class UserContainers(unittest.TestCase):
    def test_lists(self):
        for _ in range(ROUNDS):
            self.assertEqual(
                whole(UserList([1, 3, 2])),
                ([1, 3, 2], (1, 3, 2), [1, 2, 3], {1, 2, 3}, [1, 3, 2],
                 [2, 3, 1]),
            )
        self.assertEqual(whole(UserList())[:3], ([], (), []))

    def test_list_subclasses(self):
        class Plain(UserList):
            pass

        for _ in range(ROUNDS // 2):
            self.assertEqual(list(Plain([1, 2])), [1, 2])
            self.assertEqual(list(Loud([1, 2])), [10, 20])
            self.assertEqual(list(Ends([1, 2])), ["a", "b"])
            del Lazy.log[:]
            self.assertEqual(list(Lazy([1, 2])), [1, 2])
            self.assertEqual(Lazy.log, ["len"])
            self.assertEqual(tuple(Lazy([1, 2])), (1, 2))
        x = Plain([1, 2])
        x.data = (4, 5)
        self.assertEqual(list(x), [4, 5])
        del x.data
        self.assertRaises(AttributeError, list, x)
        Plain.data = [7]
        self.assertEqual(list(x), [7])
        del Plain.data
        Plain.__getitem__ = lambda self, i: (5, 6)[i]
        self.assertEqual(list(Plain([1, 2])), [5, 6])

    def test_tables(self):
        for _ in range(ROUNDS):
            for x in (UserDict(b=1, a=2), Table(b=1, a=2)):
                self.assertEqual(whole(x)[:4], (["b", "a"], ("b", "a"),
                                                ["a", "b"], {"a", "b"}))
            self.assertEqual(sorted(Members(3, 1)), [1, 3])
            self.assertEqual(sorted(list(Members(3, 1))), [1, 3])

    def test_a_length_that_is_something_else(self):
        log = []

        class Counted(Table):
            def __len__(self):
                log.append("len")
                return 1

        for _ in range(ROUNDS // 2):
            del log[:]
            self.assertEqual(list(Counted(a=1, b=2)), ["a", "b"])
            self.assertEqual(log, ["len"])

    def test_ordered_dicts_merged(self):
        od = OrderedDict(b=1, a=2)
        od.move_to_end("b")
        for _ in range(ROUNDS):
            self.assertEqual(list(kw(**od).items()), [("a", 2), ("b", 1)])
            self.assertEqual(list({**od, "c": 3}), ["a", "b", "c"])
            self.assertEqual(list({"b": 0, **od}.items()),
                             [("b", 1), ("a", 2)])
            self.assertEqual(list(reversed(od)), ["b", "a"])
            with self.assertRaisesRegex(TypeError, "multiple values"):
                kw(a=1, **od)
        self.assertEqual(list(od), ["a", "b"])
        with self.assertRaisesRegex(TypeError, "strings"):
            kw(**OrderedDict({1: 2}))

    def test_ordered_dict_subclasses(self):
        class Odd(OrderedDict):
            def __getitem__(self, k):
                return "x"

            def __reversed__(self):
                return iter("z")

        for _ in range(ROUNDS // 2):
            self.assertEqual(list(reversed(Odd(a=1))), ["z"])
            self.assertEqual(kw(**Odd(a=1)), {"a": "x"})

    def test_reversed_while_it_changes(self):
        od = OrderedDict.fromkeys("abc")
        it = reversed(od)
        self.assertEqual(next(it), "c")
        od["d"] = 1
        self.assertRaises(RuntimeError, next, it)


if __name__ == "__main__":
    unittest.main()
