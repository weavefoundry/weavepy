"""`x in seq` over lists and tuples whose items have a Python __eq__, in
warm functions: hits, misses, `not in`, native items against an instance,
an __eq__ that raises, returns NotImplemented, returns a non-bool, or has
side effects, identity before equality, and a subclass's reflected
__eq__; and "".join(reversed(s))."""

import unittest

N = 600


class E:
    def __init__(self, v):
        self.v = v

    def __eq__(self, o):
        return isinstance(o, E) and self.v == o.v

    __hash__ = None


class Sub(E):
    def __eq__(self, o):
        return "sub"


class Raises:
    def __eq__(self, o):
        raise KeyError("eq")

    __hash__ = None


class NotImpl:
    def __eq__(self, o):
        return NotImplemented

    __hash__ = None


class Truthy:
    def __eq__(self, o):
        return [1]

    __hash__ = None


class Counted:
    calls = 0

    def __eq__(self, o):
        Counted.calls += 1
        return False

    __hash__ = None


class Never:
    def __eq__(self, o):
        return False

    __hash__ = None


class MembershipTest(unittest.TestCase):
    def test_hits_and_misses(self):
        lst = [E(1), E(2), E(3)]
        tup = tuple(lst)
        for i in range(N):
            self.assertTrue(E(i % 3 + 1) in lst)
            self.assertFalse(E(9) in tup)
            self.assertTrue(E(9) not in lst)
            self.assertFalse(3 in lst)
            self.assertFalse(E(1) in [1, 2, "a"])
            self.assertTrue(lst[0] in lst)

    def test_identity_first(self):
        n = Never()
        for _ in range(N):
            self.assertTrue(n in [Never(), n])
            self.assertTrue(n in (n,))

    def test_subclass_reflected(self):
        lst = [E(1)]
        for _ in range(N):
            self.assertTrue(Sub(5) in lst)

    def test_raises(self):
        lst = [E(1), Raises()]
        for _ in range(N):
            with self.assertRaises(KeyError):
                E(7) in lst
            self.assertTrue(E(1) in lst)

    def test_not_implemented_and_truthy(self):
        for _ in range(N):
            self.assertFalse(NotImpl() in [NotImpl(), 5])
            self.assertTrue(Truthy() in [0])
            self.assertTrue(0 in [Truthy()])

    def test_side_effects(self):
        Counted.calls = 0
        lst = [Counted(), Counted(), Counted()]
        for _ in range(N):
            self.assertFalse(5 in lst)
        self.assertEqual(Counted.calls, 3 * N)

    def test_list_changed_between_tests(self):
        lst = [E(1)]
        for i in range(N):
            if i == N // 2:
                lst.append(E(2))
            self.assertEqual(E(2) in lst, i >= N // 2)


class JoinReversedTest(unittest.TestCase):
    def test_join_reversed(self):
        class S(str):
            pass

        for i in range(N):
            s = "abc" + str(i)
            self.assertEqual("".join(reversed(s)), s[::-1])
            self.assertEqual("-".join(reversed(["x", "y", S("z")])), "z-y-x")
            self.assertEqual(",".join(reversed("\u00e9t\u00e9")), "\u00e9,t,\u00e9")
            it = reversed("abcd")
            next(it)
            self.assertEqual("".join(it), "cba")
            self.assertEqual(list(it), [])
            with self.assertRaises(TypeError):
                "".join(reversed(["a", 1]))


if __name__ == "__main__":
    unittest.main()
