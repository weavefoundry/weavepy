"""Reads of dunders that nothing defines but the class itself, as Pydantic's
`cls.__pydantic_validator__` is, off classes that have a metaclass: the value
of the class (or a base) unless the metaclass has something to say of the
name, whenever it starts to, and the errors of a name that's missing."""

import abc
import unittest


class Meta(abc.ABCMeta):
    pass


def read(cls):
    return cls.__some_validator__


def table(cls):
    return cls.__some_table__


def call(cls, x):
    return cls.__some_call__(x)


def maybe(cls):
    return getattr(cls, "__some_validator__", None)


def through(obj):
    return obj.__some_validator__


def answer(self, x):
    return self, x


class MetaclassDunderValues(unittest.TestCase):
    def make(self):
        class M(Meta):
            pass

        class Base(metaclass=M):
            __some_validator__ = "base"
            __some_table__ = {"a": 1}

            @classmethod
            def __some_call__(cls, x):
                return cls, x

        class Sub(Base):
            pass

        return M, Base, Sub

    def test_values_of_the_class_and_its_bases(self):
        M, Base, Sub = self.make()
        for i in range(500):
            self.assertEqual(read(Base), "base")
            self.assertEqual(read(Sub), "base")
            self.assertIs(table(Sub), Base.__dict__["__some_table__"])
            self.assertEqual(call(Sub, i), (Sub, i))
            self.assertEqual(through(Sub()), "base")
        Sub.__some_validator__ = "sub"
        for i in range(500):
            self.assertEqual(read(Sub), "sub")
            self.assertEqual(read(Base), "base")
            self.assertEqual(through(Sub()), "sub")
        Base.__some_validator__ = "new base"
        del Sub.__some_validator__
        for i in range(500):
            self.assertEqual(read(Sub), "new base")
            self.assertEqual(maybe(Sub), "new base")
        del Base.__some_validator__
        for i in range(500):
            self.assertIsNone(maybe(Sub))
            with self.assertRaises(AttributeError) as cm:
                read(Sub)
            self.assertEqual(
                str(cm.exception),
                "type object 'Sub' has no attribute '__some_validator__'",
            )

    def test_a_metaclass_that_starts_to_define_the_name(self):
        M, Base, Sub = self.make()
        for i in range(500):
            self.assertEqual(read(Sub), "base")
        # A plain value of the metaclass comes after the class's own.
        M.__some_validator__ = "meta"
        for i in range(300):
            self.assertEqual(read(Sub), "base")
        # A data descriptor of the metaclass comes first.
        M.__some_validator__ = property(lambda cls: ("property", cls))
        for i in range(300):
            self.assertEqual(read(Sub), ("property", Sub))
            self.assertEqual(through(Sub()), "base")
        # On one of its bases too.
        del M.__some_validator__
        for i in range(300):
            self.assertEqual(read(Sub), "base")
        Meta.__some_validator__ = property(lambda cls: "of the base")
        try:
            for i in range(300):
                self.assertEqual(read(Sub), "of the base")
        finally:
            del Meta.__some_validator__
        for i in range(300):
            self.assertEqual(read(Sub), "base")
        # The metaclass's own value stands in for a missing one.
        del Base.__some_validator__
        M.__some_validator__ = 5
        for i in range(300):
            self.assertEqual(read(Sub), 5)
            self.assertRaises(AttributeError, through, Sub())

    def test_a_metaclass_that_starts_to_answer_for_names(self):
        M, Base, Sub = self.make()
        for i in range(300):
            self.assertEqual(read(Sub), "base")
        M.__getattr__ = lambda cls, name: "asked for " + name
        for i in range(300):
            self.assertEqual(read(Sub), "base")
        del Base.__some_validator__
        for i in range(300):
            self.assertEqual(read(Sub), "asked for __some_validator__")
        M.__getattribute__ = lambda cls, name: "all " + name
        for i in range(300):
            self.assertEqual(read(Sub), "all __some_validator__")
        del M.__getattribute__, M.__getattr__
        for i in range(300):
            self.assertRaises(AttributeError, read, Sub)

    def test_descriptors_of_the_class(self):
        M, Base, Sub = self.make()

        class Shows:
            def __get__(self, obj, cls):
                return obj, cls

        for i in range(200):
            self.assertEqual(read(Sub), "base")
        Base.__some_validator__ = Shows()
        Base.__some_call__ = answer
        for i in range(300):
            self.assertEqual(read(Sub), (None, Sub))
            self.assertEqual(Sub.__some_call__(1, 2), (1, 2))
            self.assertIs(Sub.__some_call__, answer)
        Base.__some_validator__ = property(lambda self: "through one")
        for i in range(300):
            self.assertIs(read(Sub), Base.__dict__["__some_validator__"])
            self.assertEqual(through(Sub()), "through one")

    def test_what_type_itself_defines(self):
        M, Base, Sub = self.make()

        def names(cls):
            return cls.__name__, cls.__qualname__.rpartition(".")[2], cls.__mro__[1]

        for i in range(300):
            self.assertEqual(names(Sub), ("Sub", "Sub", Base))
            self.assertEqual(Sub.__bases__, (Base,))
            self.assertEqual(type(Sub.__dict__).__name__, "mappingproxy")
            self.assertEqual(Sub.__abstractmethods__, frozenset())
        Sub.__name__ = "Renamed"
        self.assertEqual(names(Sub)[0], "Renamed")


if __name__ == "__main__":
    unittest.main()
