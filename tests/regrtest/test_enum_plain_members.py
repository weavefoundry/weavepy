"""Enumerations whose members are plain values, made in one step each run,
beside every shape that has to be made one member at a time."""

import enum
import unittest
from enum import (Enum, EnumType, Flag, IntEnum, IntFlag, StrEnum, auto,
                  nonmember)


class Plain(unittest.TestCase):
    def test_members_and_aliases(self):
        class A(Enum):
            X = 1
            Y = 2
            Z = 1
            W = True
            G = 2.5
            N = None
            S = 's'
            T = (1, 2)
            B = b'x'

        self.assertEqual([m.name for m in A],
                         ['X', 'Y', 'G', 'N', 'S', 'T', 'B'])
        self.assertIs(A.Z, A.X)
        self.assertIs(A.W, A.X)
        self.assertEqual(list(A.__members__),
                         ['X', 'Y', 'Z', 'W', 'G', 'N', 'S', 'T', 'B'])
        self.assertEqual([m._sort_order_ for m in A], list(range(7)))
        for m in A:
            self.assertIs(A(m.value), m)
            self.assertIs(A[m.name], m)
            self.assertIs(A.__dict__[m.name], m)
            self.assertIs(m.__objclass__, A)
            self.assertEqual(hash(m), hash(m.name))
            self.assertEqual(list(m.__dict__),
                             ['_value_', '_name_', '__objclass__',
                              '_sort_order_'])
        self.assertEqual(repr(A.G), '<A.G: 2.5>')
        self.assertRaises(ValueError, A, 3)
        self.assertEqual(A._hashable_values_,
                         [1, 2, 2.5, None, 's', (1, 2), b'x'])
        self.assertEqual(A._unhashable_values_, [])

    def test_mixed_in_types(self):
        class I(IntEnum):
            X = 1
            Y = 2
            Z = 1

        class S(StrEnum):
            X = 'a'
            Y = 'b'

        class F(float, Enum):
            A = 1.5
            B = 2
            C = '3.5'

        class T(tuple, Enum):
            A = (1, 2)
            B = (3,)

        self.assertEqual((I.X + 1, I.Z is I.X, I(2) is I.Y), (2, True, True))
        self.assertEqual((S.X + 'c', S('b') is S.Y, str(S.X)),
                         ('ac', True, 'a'))
        self.assertEqual([m.value for m in F], [1.5, 2.0, 3.5])
        self.assertEqual([m.value for m in T], [(1, 2), (3,)])

    def test_flags(self):
        class F(Flag):
            R = 1
            W = 2
            RW = 3
            Z = 0
            X = 8
            BIG = 1 << 61

        class I(IntFlag):
            R = 1
            W = 4
            ALL = 7

        class Huge(Flag):
            A = 1 << 62
            B = 1 << 70

        self.assertEqual([m.name for m in F], ['R', 'W', 'X', 'BIG'])
        self.assertEqual((F._flag_mask_, F._singles_mask_, F._all_bits_),
                         ((1 << 61) | 11, (1 << 61) | 11, (1 << 62) - 1))
        self.assertIs(F.R | F.W, F.RW)
        self.assertIs(F(0), F.Z)
        self.assertEqual(~F.R, F.W | F.X | F.BIG)
        self.assertEqual((I._flag_mask_, I._singles_mask_, I._all_bits_),
                         (7, 5, 7))
        self.assertEqual([m.name for m in I], ['R', 'W'])
        self.assertEqual(Huge._flag_mask_, (1 << 62) | (1 << 70))
        self.assertRaises(ValueError, F, 1 << 40)

    def test_auto_and_names_in_the_way(self):
        class A(Enum):
            A = auto()
            B = auto()
            C = 7
            D = auto()

        self.assertEqual([m.value for m in A], [1, 2, 7, 8])

        class M(Enum):
            value = 'v'
            name = 'n'
            other = 'o'

        self.assertEqual((M.name.name, M.value.value, M.other.name),
                         ('name', 'v', 'other'))
        self.assertIs(M('n'), M.name)

    def test_private_and_ignored(self):
        class P(Enum):
            _ignore_ = ['t']
            t = 3
            __x = 1
            _y = 2
            A = 5

        self.assertEqual([m.name for m in P], ['_y', 'A'])
        self.assertEqual(P._Plain__x if hasattr(P, '_Plain__x')
                         else P._P__x, 1)
        self.assertFalse(hasattr(P, 't'))


class OneAtATime(unittest.TestCase):
    def test_methods_between(self):
        class E(Enum):
            A = 1

            def double(self):
                return self.value * 2

            @property
            def five(self):
                return 5
            B = 2

        self.assertEqual((E.B.double(), E.A.five, len(E)), (4, 5, 2))

    def test_init_and_new(self):
        class I(Enum):
            A = (1, 2)
            B = (3, 4)

            def __init__(self, a, b):
                self.a = a
                self.b = b

        class N(int, Enum):
            A = 1
            B = 2

            def __new__(cls, v):
                o = int.__new__(cls, v * 10)
                o._value_ = v
                return o

        self.assertEqual((I.B.a, I.B.b, I.B.value), (3, 4, (3, 4)))
        self.assertEqual((N.B + 0, N.B.value, N(2) is N.B), (20, 2, True))

    def test_values_without_a_hash(self):
        class U(Enum):
            L = [1]
            D = {}
            T = ([1],)
            X = [1]
            P = 1

        self.assertIs(U.X, U.L)
        self.assertIs(U([1]), U.L)
        self.assertIs(U(1), U.P)
        self.assertEqual([m.name for m in U], ['L', 'D', 'T', 'P'])

    def test_floats(self):
        class F(Enum):
            NAN = float('nan')
            NA2 = float('nan')
            Z = 0.0
            NZ = -0.0

        self.assertEqual([m.name for m in F], ['NAN', 'NA2', 'Z'])
        self.assertIs(F.NZ, F.Z)

    def test_hooks_see_the_members_before_them(self):
        seen = []

        class Hook:
            def __set_name__(self, owner, name):
                seen.append((name, list(owner._member_map_)))

        class Mixed(Enum):
            A = 1
            B = 2
            hook = nonmember(Hook())
            C = 3

        class Direct:
            def __set_name__(self, owner, name):
                seen.append((name, list(owner._member_map_)))

            def __get__(self, instance, owner=None):
                return 9

        class Between(Enum):
            A = 1
            B = 2
            hook = Direct()
            C = 3

        self.assertEqual(seen[-1], ('hook', ['A', 'B']))
        self.assertEqual([m.name for m in Mixed], ['A', 'B', 'C'])
        self.assertEqual([m.name for m in Between], ['A', 'B', 'C'])
        self.assertEqual(Between.hook, 9)

    def test_a_metaclass_that_watches(self):
        seen = []

        class Meta(EnumType):
            def __setattr__(cls, name, value):
                seen.append(name)
                super().__setattr__(name, value)

        class E(Enum, metaclass=Meta):
            A = 1
            B = 2

        self.assertEqual([n for n in seen if n in 'AB'], ['A', 'B'])
        self.assertEqual([m.value for m in E], [1, 2])

    def test_a_member_setattr(self):
        seen = []

        class E(Enum):
            A = 1
            B = 2

            def __setattr__(self, name, value):
                seen.append(name)
                object.__setattr__(self, name, value)

        self.assertEqual(seen.count('_name_'), 2)
        self.assertEqual(E.B.value, 2)

    def test_subclasses(self):
        class Base(Enum):
            def hi(self):
                return self.name

        class Derived(Base):
            hi2 = 1
            hi = 2

        self.assertEqual((Derived.hi2.name, Derived.hi.value), ('hi2', 2))
        with self.assertRaises(TypeError):
            class Extended(Derived):
                Q = 3

    def test_errors(self):
        with self.assertRaises(TypeError):
            class Twice(Enum):
                A = 1
                A = 2
        with self.assertRaises(ValueError):
            class Reserved(Enum):
                mro = 1
        with self.assertRaises(ValueError):
            class Text(IntEnum):
                A = 1
                B = 'x'
        with self.assertRaises(TypeError):
            class Number(StrEnum):
                A = 'a'
                B = 1
        with self.assertRaises(TypeError):
            class Ordered(Enum):
                _order_ = 'B A'
                A = 1
                B = 2
        with self.assertRaises(ValueError):
            @enum.unique
            class Same(Enum):
                A = 1
                B = 1

    def test_functional(self):
        E = Enum('E', 'A B C')
        self.assertEqual([m.value for m in E], [1, 2, 3])
        E = Enum('E', {'A': 1, 'B': 1})
        self.assertIs(E.B, E.A)
        E = IntFlag('E', ['P', 'Q'])
        self.assertEqual([m.value for m in E], [1, 2])
        with self.assertRaises(AttributeError):
            E.P = 1
        with self.assertRaises(AttributeError):
            del E.P

    def test_many_times(self):
        for i in range(120):
            class E(Enum):
                A = i
                B = i + 1
                C = i

            class F(IntFlag):
                A = 1
                B = 2

            self.assertEqual((E.C is E.A, E(i + 1).name, F(3).value),
                             (True, 'B', 3))


if __name__ == '__main__':
    unittest.main()
