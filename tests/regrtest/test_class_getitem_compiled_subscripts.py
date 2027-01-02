"""cls[key] in warm functions for classes whose __class_getitem__ is
Python code: typing.Generic subclasses, an implicit and an explicit
classmethod, one that raises, one replaced mid-loop, one set to None,
a metaclass __getitem__ that comes first, and subclasses inheriting
the method."""

import typing
import unittest

N = 600
T = typing.TypeVar("T")


class G(typing.Generic[T]):
    pass


class Plain:
    def __class_getitem__(cls, key):
        return (cls.__name__, key)


class Explicit:
    @classmethod
    def __class_getitem__(cls, key):
        return ("explicit", cls.__name__, key)


class Child(Plain):
    pass


class Raises:
    def __class_getitem__(cls, key):
        raise LookupError(key)


class Meta(type):
    def __getitem__(cls, key):
        return ("meta", key)


class WithMeta(metaclass=Meta):
    def __class_getitem__(cls, key):
        return ("class", key)


class Opted:
    __class_getitem__ = None


def sub(c, k):
    return c[k]


class ClassGetitemTest(unittest.TestCase):
    def test_generic(self):
        for _ in range(N):
            a = G[int]
            self.assertIs(typing.get_origin(a), G)
            self.assertEqual(typing.get_args(a), (int,))
            self.assertEqual(G[str], G[str])

    def test_plain_explicit_and_inherited(self):
        for i in range(N):
            self.assertEqual(Plain[i], ("Plain", i))
            self.assertEqual(Explicit[i], ("explicit", "Explicit", i))
            self.assertEqual(Child[i], ("Child", i))
            self.assertEqual(sub(Plain, i), ("Plain", i))
            self.assertEqual(sub(Child, "k"), ("Child", "k"))

    def test_raises_and_opted_out(self):
        for i in range(N):
            with self.assertRaises(LookupError):
                Raises[i]
            with self.assertRaises(TypeError):
                Opted[i]

    def test_metaclass_first(self):
        for i in range(N):
            self.assertEqual(WithMeta[i], ("meta", i))

    def test_replaced_mid_loop(self):
        class R:
            def __class_getitem__(cls, key):
                return 1

        seen = []
        for i in range(N):
            if i == N // 2:
                R.__class_getitem__ = classmethod(lambda cls, key: 2)
            seen.append(R[i])
        self.assertEqual(seen, [1] * (N // 2) + [2] * (N - N // 2))

    def test_several_classes_at_one_site(self):
        classes = [Plain, Explicit, Child, WithMeta]
        for i in range(N // 4):
            self.assertEqual(
                [sub(c, i) for c in classes],
                [("Plain", i), ("explicit", "Explicit", i), ("Child", i), ("meta", i)],
            )


if __name__ == "__main__":
    unittest.main()
