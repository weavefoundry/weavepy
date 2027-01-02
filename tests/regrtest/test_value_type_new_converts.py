"""T.__new__(Sub, value) of the immutable built-in types converts its value
as T(value) does, a class shows its metaclass's __repr__ inside a container,
and tuple() and list() count their arguments."""

import enum
import unittest


class Index:
    def __index__(self):
        return 3


class AsFloat:
    def __float__(self):
        return 2.5


class I(int):
    pass


class F(float):
    pass


class C(complex):
    pass


class S(str):
    pass


class B(bytes):
    pass


class T(tuple):
    pass


class Z(frozenset):
    pass


class Meta(type):
    def __repr__(cls):
        return '<<%s>>' % cls.__name__


class Shown(metaclass=Meta):
    pass


class BadMeta(type):
    def __repr__(cls):
        raise ZeroDivisionError('repr')


class Bad(metaclass=BadMeta):
    pass


class E(enum.Enum):
    A = 1


class New(unittest.TestCase):
    def test_as_the_constructor(self):
        samples = (None, [], [1, 2], '12', 'x', b'7', 1.5, 3, True, 2 + 1j,
                   Index(), AsFloat(), I(4), F(2.5), S('q'), T((1,)), (1,),
                   {1: 2}, 10 ** 30, range(2), ...)
        for sub in (I, F, C, S, B, T, Z):
            base = sub.__mro__[1]
            for value in samples:
                if base is bytes and isinstance(value, int) and value > 99:
                    continue
                with self.subTest(sub=sub, value=value):
                    try:
                        want = base(value)
                    except Exception as e:
                        self.assertRaises(type(e), base.__new__, sub, value)
                        continue
                    got = base.__new__(sub, value)
                    self.assertIs(type(got), sub)
                    if want == want:
                        self.assertEqual(got, want)

    def test_more_arguments(self):
        self.assertEqual(int.__new__(I, 'ff', 16), 255)
        self.assertEqual(complex.__new__(C, 1, 2), 1 + 2j)
        self.assertEqual(bytes.__new__(B, 'x', 'utf8'), b'x')
        self.assertEqual(str.__new__(S, b'x', 'ascii'), 'x')
        self.assertRaises(TypeError, float.__new__, F, '1', 2)
        self.assertRaises(TypeError, tuple.__new__, T, (), 1)
        self.assertRaises(TypeError, tuple, (), 1)
        self.assertRaises(TypeError, list, (), 1)

    def test_from_an_overriding_new(self):
        class Price(float):
            def __new__(cls, value, unit):
                self = super().__new__(cls, value)
                self.unit = unit
                return self

        for value in ('2.5', 2.5, AsFloat()):
            p = Price(value, 'm')
            self.assertEqual((p + 1, p.unit), (3.5, 'm'))
        self.assertRaises(ValueError, Price, 'x', 'm')
        self.assertRaises(TypeError, Price, None, 'm')

    def test_int_enum_refuses_none(self):
        with self.assertRaisesRegex(TypeError, 'int\\(\\) argument'):
            class Broken(enum.IntEnum):
                A = 1
                B = None


class ClassRepr(unittest.TestCase):
    def test_inside_containers(self):
        self.assertEqual(repr([Shown]), '[<<Shown>>]')
        self.assertEqual(repr((Shown, 1)), '(<<Shown>>, 1)')
        self.assertEqual(repr({Shown: Shown}), '{<<Shown>>: <<Shown>>}')
        self.assertEqual(repr({Shown}), '{<<Shown>>}')
        self.assertEqual(str([[Shown]]), '[[<<Shown>>]]')
        self.assertEqual(f'{[E]}', "[<enum 'E'>]")
        self.assertEqual('%r' % ((E, int),), "(<enum 'E'>, <class 'int'>)")

    def test_errors_pass_through(self):
        for value in ([Bad], (Bad,), {1: Bad}):
            self.assertRaises(ZeroDivisionError, repr, value)
        self.assertEqual(repr([1]), '[1]')


if __name__ == '__main__':
    unittest.main()
