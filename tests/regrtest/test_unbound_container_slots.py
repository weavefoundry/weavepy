"""Container slot methods called unbound (list.__len__(x)) check their
receiver's class, as CPython's slot wrappers do."""

import unittest


class UnboundContainerSlots(unittest.TestCase):
    def test_wrong_receiver_raises(self):
        cases = [
            (list.__len__, "ab", "list", "str"),
            (tuple.__len__, [1], "tuple", "list"),
            (set.__len__, frozenset(), "set", "frozenset"),
            (dict.__iter__, [], "dict", "list"),
            (bytes.__len__, bytearray(), "bytes", "bytearray"),
            (range.__len__, [1], "range", "list"),
            (type({}.keys()).__len__, {}, "dict_keys", "dict"),
        ]
        for f, x, owner, got in cases:
            with self.subTest(owner=owner, got=got):
                with self.assertRaises(TypeError) as cm:
                    f(x)
                self.assertEqual(
                    str(cm.exception),
                    f"descriptor '{f.__name__}' requires a '{owner}' object but received a '{got}'",
                )
        with self.assertRaises(TypeError):
            str.__contains__(b"a", 1)

    def test_right_receivers(self):
        class L(list):
            pass

        for _ in range(300):
            self.assertEqual(list.__len__(L([1, 2])), 2)
            self.assertEqual(next(list.__iter__(L([1]))), 1)
            self.assertTrue(list.__contains__(L([3]), 3))
            self.assertEqual([1, 2].__len__(), 2)
            self.assertTrue("abc".__contains__("b"))
            self.assertEqual(frozenset.__len__(frozenset({1})), 1)
            self.assertEqual(type({}.keys()).__len__({1: 2}.keys()), 1)
            self.assertEqual(list(dict.__iter__({1: 2})), [1])


if __name__ == "__main__":
    unittest.main()
