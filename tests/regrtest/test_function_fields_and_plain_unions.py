"""A function's computed fields (`__type_params__`, `__closure__`,
`__dict__`, ...) read directly, through getattr() and hasattr(), and with
values stored over them; and unions of plain classes (`int | None`)
compared, hashed and asked for `__origin__`, next to unions whose members
have their own `__eq__`/`__hash__`, in loops long enough for every tier."""

import typing
import unittest

N = 3000


def plain(a, b=1, *, c=2):
    return a


def outer():
    x = 1

    def inner():
        return x

    return inner


class Meta(type):
    def __eq__(cls, other):
        return isinstance(other, Meta)

    def __hash__(cls):
        return 7


class A(metaclass=Meta):
    pass


class B(metaclass=Meta):
    pass


class FunctionFieldsAndPlainUnions(unittest.TestCase):
    def test_computed_fields(self):
        inner = outer()
        for _ in range(N):
            self.assertEqual(plain.__type_params__, ())
            self.assertIsNone(plain.__closure__)
            self.assertIsNone(plain.__annotate__)
            self.assertEqual(len(inner.__closure__), 1)
            self.assertEqual(inner.__closure__[0].cell_contents, 1)
            self.assertIs(plain.__globals__, globals())
            self.assertEqual(plain.__defaults__, (1,))
            self.assertEqual(plain.__kwdefaults__, {"c": 2})

    def test_dict_identity_and_creation(self):
        def f():
            pass

        seen = []
        for i in range(N):
            d = f.__dict__
            seen.append(d)
            if i == N // 2:
                f.mark = i
        self.assertTrue(all(d is seen[0] for d in seen))
        self.assertEqual(f.__dict__, {"mark": N // 2})

    def test_stored_values_win(self):
        def f():
            pass

        out = []
        for i in range(N):
            if i == N // 3:
                f.__type_params__ = ()
            if i == N // 2:
                f.__dict__["__closure__"] = "shadow"
            out.append((f.__type_params__, f.__closure__))
        self.assertEqual(out[0], ((), None))
        self.assertEqual(out[-1], ((), None))
        with self.assertRaises(TypeError):
            f.__type_params__ = [1]

    def test_getattr_and_hasattr(self):
        inner = outer()
        for _ in range(N):
            self.assertEqual(getattr(plain, "__type_params__", None), ())
            self.assertIsNone(getattr(plain, "__closure__", 5))
            self.assertEqual(getattr(inner, "__closure__", None), inner.__closure__)
            self.assertTrue(hasattr(plain, "__type_params__"))
            self.assertTrue(hasattr(plain, "__code__"))
            self.assertFalse(hasattr(plain, "__wrapped__"))
            self.assertEqual(getattr(plain, "__signature__", "none"), "none")

    def test_plain_union_eq_and_hash(self):
        u1 = int | None
        u2 = typing.Optional[int]
        u3 = None | int
        u4 = int | str
        for _ in range(N):
            self.assertTrue(u1 == u2)
            self.assertTrue(u1 == u3)
            self.assertFalse(u1 != u3)
            self.assertFalse(u1 == u4)
            self.assertTrue(u1 != u4)
            self.assertEqual(hash(u1), hash(u3))
            self.assertEqual(hash(u1), hash(frozenset([int, type(None)])))
            self.assertNotEqual(u1, int)
        self.assertEqual({u1: 1}[u3], 1)

    def test_unions_with_hooks(self):
        u = A | int
        v = B | int
        for _ in range(N):
            self.assertTrue(u == v)
            self.assertEqual(hash(u), hash(v))
            self.assertEqual(hash(u), hash(B | int))
            self.assertFalse(u == (A | str))

    def test_union_origin(self):
        u = int | None
        g = typing.List[int]
        for _ in range(N):
            self.assertIs(u.__origin__, typing.Union)
            self.assertIs(typing.get_origin(u), typing.Union)
            self.assertTrue(hasattr(u, "__origin__"))
            self.assertIs(getattr(u, "__origin__", None), typing.Union)
            self.assertEqual(u.__args__, (int, type(None)))
            self.assertIs(g.__origin__, list)

    def test_get_type_hints(self):
        def f(a: int, b: "str" = "x") -> typing.Optional[int]:
            return None

        for _ in range(N // 10):
            self.assertEqual(
                typing.get_type_hints(f),
                {"a": int, "b": str, "return": typing.Optional[int]},
            )


if __name__ == "__main__":
    unittest.main()
