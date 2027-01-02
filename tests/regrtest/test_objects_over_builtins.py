"""Instances of classes over built-in types, enumerations, named tuples and
exceptions: what is asked of them many times over, and again once their class
has changed."""

import abc
import collections
import copy
import copyreg
import enum
import functools
import operator
import pickle
import typing
import unittest

T = typing.TypeVar("T")
N = 400


class Text(str):
    pass


class Whole(int):
    pass


class Row(tuple):
    __slots__ = ()


class Items(list):
    pass


class Table(dict):
    pass


class Color(enum.StrEnum):
    RED = "red"
    BLUE = "blue"

    @property
    def size(self):
        return len(self.value)


class Level(enum.IntEnum):
    LOW = 1
    HIGH = 2


class Mode(enum.Flag):
    READ = 1
    WRITE = 2


class Pair(collections.namedtuple("Pair", "a b")):
    pass


class Slim(collections.namedtuple("Slim", "a b")):
    __slots__ = ()


class Got(tuple):
    a = property(operator.itemgetter(0))
    both = property(operator.itemgetter(1, 0))
    sized = property(operator.attrgetter("__class__.__name__"))
    called = property(functools.partial(lambda x, y: (x, len(y)), 7))


class Shape(abc.ABC):
    def __init__(self, a):
        self.a = a

    @abc.abstractmethod
    def area(self):
        raise NotImplementedError


class Square(Shape):
    def area(self):
        return self.a


class Box(typing.Generic[T]):
    def __init__(self, a):
        self.a = a


class HasA(typing.Protocol):
    a: int


class Held(HasA):
    def __init__(self, a):
        self.a = a


class Fault(Exception):
    def __init__(self, a):
        super().__init__(a)
        self.a = a


def each(f, *args):
    """The one result of `f` called over and over."""
    first = f(*args)
    for _ in range(N):
        r = f(*args)
        if r != first:
            raise AssertionError(f"{r!r} after {first!r}")
    return first


class Orderings(unittest.TestCase):
    def test_strings(self):
        def lt(x, y):
            return x < y, x <= y, x > y, x >= y

        a, b = Text("a"), Text("b")
        self.assertEqual(each(lt, a, b), (True, True, False, False))
        self.assertEqual(each(lt, a, "a"), (False, True, False, True))
        self.assertEqual(each(lt, "b", a), (False, False, True, True))
        self.assertEqual(each(lt, Color.RED, Color.BLUE), (False, False, True, True))
        self.assertEqual(each(lt, Color.RED, "s"), (True, True, False, False))
        with self.assertRaises(TypeError):
            lt(a, 1)
        with self.assertRaises(TypeError):
            lt(1, a)

    def test_other_values(self):
        def lt(x, y):
            return x < y, x <= y, x > y, x >= y

        self.assertEqual(each(lt, Row((1, 2)), Row((1, 3))), (True, True, False, False))
        self.assertEqual(each(lt, Items([2]), Items([1, 5])), (False, False, True, True))
        self.assertEqual(each(lt, Slim(1, 2), (1, 2)), (False, True, False, True))
        with self.assertRaises(TypeError):
            lt(Row((1,)), Items([1]))

    def test_methods_of_its_own(self):
        class Back(str):
            def __lt__(self, other):
                return str.__gt__(self, other)

        def lt(x, y):
            return x < y

        self.assertIs(each(lt, Back("a"), Back("b")), False)
        self.assertIs(each(lt, "a", Back("b")), True)

        class Forth(Text):
            def __gt__(self, other):
                return "asked"

        # (The right operand's class is over the left's: it's asked first.)
        self.assertEqual(each(lt, Text("a"), Forth("b")), "asked")
        self.assertEqual(each(lt, "a", Forth("b")), "asked")

    def test_a_class_changes(self):
        class Late(str):
            pass

        def lt(x, y):
            return x < y

        a, b = Late("a"), Late("b")
        self.assertIs(each(lt, a, b), True)
        Late.__lt__ = lambda self, other: "late"
        self.assertEqual(each(lt, a, b), "late")
        del Late.__lt__
        self.assertIs(each(lt, a, b), True)

    def test_least_and_most(self):
        xs = [Text("b"), Text("a"), Text("c")]
        self.assertEqual(each(lambda: (min(xs), max(xs), sorted(xs))), ("a", "c", ["a", "b", "c"]))
        key = operator.attrgetter("size")
        self.assertIs(each(lambda: max(Color, key=key)), Color.BLUE)
        self.assertEqual(each(lambda: sorted(Color, key=key)), [Color.RED, Color.BLUE])


class Contents(unittest.TestCase):
    def test_lists_of_them(self):
        def both(x):
            return list(x), tuple(x)

        self.assertEqual(each(both, Text("a\u00e9b")), (["a", "\u00e9", "b"], ("a", "\u00e9", "b")))
        self.assertEqual(each(both, Pair(1, 2)), ([1, 2], (1, 2)))
        self.assertEqual(each(both, Items([1, 2])), ([1, 2], (1, 2)))
        self.assertEqual(each(both, Table(a=1, b=2)), (["a", "b"], ("a", "b")))
        self.assertEqual(each(both, Color.RED), (["r", "e", "d"], ("r", "e", "d")))
        self.assertIsNot(list(xs := Items([1])), xs)

    def test_an_iter_of_its_own(self):
        class Twice(tuple):
            def __iter__(self):
                for x in tuple.__iter__(self):
                    yield x
                    yield x

        def both(x):
            return list(x), tuple(x)

        def spread(x):
            return (lambda *a: a)(*x)

        self.assertEqual(each(both, Twice((1, 2))), ([1, 1, 2, 2], (1, 1, 2, 2)))
        self.assertEqual(each(spread, Twice((1, 2))), (1, 1, 2, 2))

        class Late(list):
            pass

        x = Late([1, 2])
        self.assertEqual(each(both, x), ([1, 2], (1, 2)))
        self.assertEqual(each(spread, x), (1, 2))
        Late.__iter__ = lambda self: iter("late")
        self.assertEqual(each(both, x), (list("late"), tuple("late")))
        self.assertEqual(each(spread, x), tuple("late"))

    def test_star_calls(self):
        def two(a, b):
            return b, a

        def call(f, x):
            return f(*x)

        self.assertEqual(each(call, two, Pair(1, 2)), (2, 1))
        self.assertEqual(each(call, two, Slim(1, 2)), (2, 1))
        self.assertEqual(each(call, two, Row((1, 2))), (2, 1))
        self.assertEqual(each(call, two, Items([1, 2])), (2, 1))
        self.assertEqual(each(call, two, Text("ab")), ("b", "a"))
        self.assertEqual(each(call, two, Table(a=1, b=2)), ("b", "a"))
        with self.assertRaisesRegex(TypeError, "missing 1 required"):
            call(two, Row((1,)))
        with self.assertRaisesRegex(TypeError, "takes 2 positional"):
            call(two, Row((1, 2, 3)))
        kept = Items([1, 2])
        self.assertEqual(call(lambda *a: a, kept), (1, 2))
        self.assertEqual(kept, [1, 2])


class Numbers(unittest.TestCase):
    def test_int_of_text(self):
        self.assertEqual(each(int, Text(" 42 ")), 42)
        self.assertEqual(each(float, Text("1.5")), 1.5)
        self.assertEqual(int(Text("7" * 40)), int("7" * 40))

        def bad():
            try:
                int(Text("x1"))
            except ValueError as e:
                return str(e)

        self.assertEqual(each(bad), "invalid literal for int() with base 10: 'x1'")

        class Late(str):
            pass

        x = Late("3")
        self.assertEqual(each(int, x), 3)
        Late.__int__ = lambda self: 99
        self.assertEqual(each(int, x), 99)
        del Late.__int__
        Late.__index__ = lambda self: 98
        self.assertEqual(each(int, x), 98)

    def test_an_index(self):
        xs = list(range(10, 20))

        def at(xs, i):
            return xs[i]

        self.assertEqual(each(at, xs, Whole(3)), 13)
        self.assertEqual(each(at, xs, Whole(-1)), 19)
        self.assertEqual(each(at, xs, Level.HIGH), 12)
        self.assertEqual(each(at, tuple(xs), Level.HIGH), 12)
        self.assertEqual(each(at, "abc", Level.HIGH), "c")
        with self.assertRaises(IndexError):
            at(xs, Whole(10))

        # An int's own value is the index, whatever its class says.
        class Odd(int):
            def __index__(self):
                return 5

        self.assertEqual(each(at, xs, Odd(1)), 11)
        self.assertEqual(each(at, {1: "one"}, Whole(1)), "one")


class Attributes(unittest.TestCase):
    def test_vars(self):
        for make in (
            lambda: Pair(1, 2),
            lambda: Whole(1),
            lambda: Text("a"),
            lambda: Items(),
            lambda: Table(k=1),
            lambda: Fault(1),
            lambda: Square(1),
        ):
            x = make()
            x.extra = 5
            self.assertEqual(each(lambda: vars(x)["extra"]), 5)
            self.assertIs(vars(x), x.__dict__)
            vars(x)["more"] = 6
            self.assertEqual(x.more, 6)
        with self.assertRaises(TypeError):
            each(vars, Slim(1, 2))
        self.assertEqual(vars(Fault(3)), {"a": 3})

        class Own(dict):
            def __init__(self):
                self["k"] = 1
                self.__dict__ = self

        own = Own()
        self.assertIs(each(lambda: vars(own)), own)

        class Told(int):
            @property
            def __dict__(self):
                return {"told": 1}

        self.assertEqual(each(vars, Told(1)), {"told": 1})

    def test_getters_that_are_objects(self):
        x = Got((3, 4))

        def read(x):
            return x.a, x.both, x.sized, x.called

        self.assertEqual(each(read, x), (3, (4, 3), "Got", (7, 2)))
        self.assertEqual(each(lambda: getattr(x, "a")), 3)
        self.assertIs(each(lambda: hasattr(x, "a")), True)
        self.assertEqual(each(lambda: max([x, Got((9, 1))], key=operator.attrgetter("a"))), (9, 1))
        with self.assertRaises(IndexError):
            for _ in range(N):
                Got(()).a

        class Asked(tuple):
            a = property(operator.attrgetter("nothing"))

            def __getattr__(self, name):
                return "asked " + name

        # (The hook answers for the getter's own read.)
        self.assertEqual(each(lambda: Asked().a), "asked nothing")

        class Unasked(tuple):
            a = property(operator.attrgetter("nothing"))

        def miss():
            try:
                Unasked().a
            except AttributeError as e:
                return str(e)

        self.assertEqual(each(miss), "'Unasked' object has no attribute 'nothing'")

    def test_a_getter_replaced(self):
        class Late(tuple):
            a = property(operator.itemgetter(0))

        x = Late((1, 2))

        def read(x):
            return x.a

        self.assertEqual(each(read, x), 1)
        Late.a = property(operator.itemgetter(1))
        self.assertEqual(each(read, x), 2)
        Late.a = property(lambda self: len(self) + 10)
        self.assertEqual(each(read, x), 12)
        Late.a = 5
        self.assertEqual(each(read, x), 5)

    def test_names_asked_for(self):
        for x in (Whole(1), Text("a"), Items([1]), Table(), Pair(1, 2), Row((1,))):
            with self.subTest(type(x).__name__):
                has = lambda name: hasattr(x, name)
                get = lambda name: getattr(x, name, "none")
                self.assertIs(each(has, "missing"), False)
                self.assertEqual(each(get, "missing"), "none")
                if isinstance(x, Row):
                    continue
                x.missing = 3
                self.assertIs(each(has, "missing"), True)
                self.assertEqual(each(get, "missing"), 3)
                del x.missing
                self.assertIs(each(has, "missing"), False)
                self.assertEqual(each(get, "missing"), "none")
                type(x).missing = 4
                try:
                    self.assertIs(each(has, "missing"), True)
                    self.assertEqual(each(get, "missing"), 4)
                    x.missing = 5
                    self.assertEqual(each(get, "missing"), 5)
                    del x.missing
                finally:
                    del type(x).missing
                self.assertIs(each(has, "missing"), False)

    def test_what_the_value_has(self):
        self.assertTrue(each(hasattr, Whole(1), "real"))
        self.assertEqual(each(getattr, Whole(4), "numerator"), 4)
        self.assertTrue(each(hasattr, Text(), "upper"))
        self.assertEqual(each(lambda: getattr(Items([2, 2]), "count")(2)), 2)
        self.assertEqual(each(getattr, Pair(5, 6), "b"), 6)
        self.assertTrue(each(hasattr, Pair(5, 6), "_fields"))

        class Asked(int):
            def __getattr__(self, name):
                if name.startswith("no"):
                    raise AttributeError(name)
                return name.upper()

        x = Asked(1)
        self.assertEqual(each(getattr, x, "other"), "OTHER")
        self.assertEqual(each(getattr, x, "none", 0), 0)
        self.assertIs(each(hasattr, x, "nothing"), False)
        self.assertEqual(each(getattr, x, "real"), 1)

    def test_properties_by_name(self):
        class P(int):
            @property
            def twice(self):
                return self * 2

            @twice.setter
            def twice(self, v):
                self.set_to = v

            @property
            def fails(self):
                raise AttributeError("no")

        x = P(4)
        self.assertEqual(each(getattr, x, "twice"), 8)
        self.assertIs(each(hasattr, x, "fails"), False)
        self.assertEqual(each(getattr, x, "fails", 1), 1)
        for i in range(N):
            setattr(x, "twice", i)
            self.assertEqual(x.set_to, i)
        self.assertEqual(each(getattr, Color.RED, "size"), 3)
        self.assertEqual(each(getattr, Color.RED, "value"), "red")
        self.assertEqual(each(getattr, Level.LOW, "name"), "LOW")


class OffTheClass(unittest.TestCase):
    def test_reads(self):
        def read():
            return str.__format__, str.__str__, object.__repr__, int.__format__, Square.__repr__

        first = read()
        for _ in range(N):
            for a, b in zip(first, read()):
                self.assertIs(a, b)
        self.assertIs(first[0], vars(str)["__format__"])
        self.assertIs(first[4], object.__repr__)
        self.assertIsNot(first[1], object.__str__)
        self.assertEqual(each(lambda: str.__format__(Color.RED, ">5")), "  red")
        self.assertEqual(each(lambda: int.__format__(Level.HIGH, "03")), "002")
        self.assertEqual(each(lambda: object.__str__(Text("a"))), "'a'")
        self.assertEqual(each(lambda: str.__str__(Text("a"))), "a")
        with self.assertRaises(TypeError):
            str.__str__(1)

    def test_a_class_changes(self):
        class Late:
            pass

        def read():
            return Late.__repr__, Late.__str__, Late.__format__

        self.assertEqual(each(read), (object.__repr__, object.__str__, object.__format__))
        Late.__repr__ = f = lambda self: "late"
        self.assertEqual(each(read), (f, object.__str__, object.__format__))
        del Late.__repr__
        self.assertEqual(each(read), (object.__repr__, object.__str__, object.__format__))

        class Meta(type):
            def __repr__(cls):
                return "a class"

        class Under(metaclass=Meta):
            pass

        self.assertIs(each(lambda: Under.__repr__), object.__repr__)
        self.assertEqual(each(lambda: repr(Under)), "a class")

    def test_text_of_members(self):
        self.assertEqual(each(lambda: f"{Mode.READ}|{Mode.READ:>10}"), "Mode.READ| Mode.READ")
        self.assertEqual(each(lambda: f"{Color.RED:>4}{Level.LOW:02}"), " red01")
        self.assertEqual(each(lambda: "%s %r" % (Mode.WRITE, Mode.WRITE)), "Mode.WRITE <Mode.WRITE: 2>")
        self.assertEqual(each(lambda: str(Items([1, "a"])) + repr(Text("a"))), "[1, 'a']'a'")


class Patterns(unittest.TestCase):
    def test_classes_of_other_metaclasses(self):
        def kind(x):
            match x:
                case Mode(name="READ"):
                    return "read"
                case Mode(name=n):
                    return n
                case Level(value=2):
                    return "high"
                case Color(size=3):
                    return "three"
                case Square(a=1):
                    return "one"
                case Shape(a=a):
                    return a
                case Got(a=1):
                    return "got one"
                case Got(nothing=_):
                    return "never"
                case Fault(a=a):
                    return "fault", a
            return None

        for x, want in (
            (Mode.READ, "read"),
            (Mode.WRITE, "WRITE"),
            (Level.HIGH, "high"),
            (Level.LOW, None),
            (Color.RED, "three"),
            (Color.BLUE, None),
            (Square(1), "one"),
            (Square(5), 5),
            (Got((1, 2)), "got one"),
            (Got((2, 2)), None),
            (Fault(3), ("fault", 3)),
        ):
            with self.subTest(x):
                self.assertEqual(each(kind, x), want)

    def test_a_check_of_the_metaclass(self):
        class Meta(type):
            def __instancecheck__(cls, x):
                return x == 1 or type.__instancecheck__(cls, x)

            __match_args__ = ("real",)

        class One(metaclass=Meta):
            a = 2

        def kind(x):
            match x:
                case One(a=2):
                    return "a"
                case One(r):
                    return r
            return None

        self.assertEqual(each(kind, One()), "a")
        self.assertEqual(each(kind, 1), 1)
        self.assertIsNone(each(kind, 2))

    def test_an_error_goes_on(self):
        class Bad(tuple):
            @property
            def a(self):
                raise ZeroDivisionError

        def kind(x):
            match x:
                case Bad(a=1):
                    return 1

        for _ in range(N):
            with self.assertRaises(ZeroDivisionError):
                kind(Bad())


class Sets(unittest.TestCase):
    def test_adds(self):
        class Key:
            def __init__(self, a):
                self.a = a

            def __eq__(self, other):
                return self.a == other.a

            def __hash__(self):
                return hash(self.a)

        def fill(keys):
            seen = set()
            for k in keys:
                seen.add(k)
                seen.add(k)
            return len(seen)

        self.assertEqual(each(fill, [Key(i % 5) for i in range(20)]), 5)
        self.assertEqual(each(fill, list(Color) + ["red", "blue", "green"]), 3)
        self.assertEqual(each(fill, [Mode.READ, Mode.WRITE, Mode.READ | Mode.WRITE]), 3)
        self.assertEqual(each(fill, [Level.LOW, 1, 1.0, True, Whole(1)]), 1)
        self.assertEqual(each(fill, [Pair(1, 2), (1, 2), Slim(1, 2)]), 1)

        calls = []

        class Loud(Key):
            def __hash__(self):
                calls.append(self.a)
                return hash(self.a)

            __eq__ = Key.__eq__

        self.assertEqual(fill([Loud(1), Loud(1), Loud(2)]), 2)
        self.assertEqual(calls, [1, 1, 1, 1, 2, 2])

        class NoHash(Key):
            __hash__ = None

        with self.assertRaises(TypeError):
            fill([NoHash(1)])


class Reduced(unittest.TestCase):
    def test_copies(self):
        for x in (Square(1), Box(1), Held(1), Fault(1), Pair(1, 2)):
            with self.subTest(type(x).__name__):
                x.more = [1]
                for _ in range(50):
                    for y in (copy.copy(x), copy.deepcopy(x), pickle.loads(pickle.dumps(x))):
                        self.assertIs(type(y), type(x))
                        self.assertEqual(vars(y), vars(x))
                self.assertIs(copy.copy(x).more, x.more)
                self.assertIsNot(copy.deepcopy(x).more, x.more)

    def test_what_a_class_gives(self):
        f, args, state, *rest = Square(1).__reduce_ex__(2)
        self.assertIs(f, copyreg.__newobj__)
        self.assertEqual((args, state, rest), ((Square,), {"a": 1}, [None, None]))
        self.assertEqual(Slim(1, 2).__reduce_ex__(2)[1:3], ((Slim, 1, 2), None))

    def test_states(self):
        self.assertEqual(each(lambda: Square(1).__getstate__()), {"a": 1})
        self.assertIsNone(each(lambda: Slim(1, 2).__getstate__()))
        self.assertIsNone(object().__getstate__())
        self.assertIsNone(Whole(1).__getstate__())

        class Slots:
            __slots__ = ("a", "b")

        x = Slots()
        self.assertIsNone(x.__getstate__())
        x.a = 1
        self.assertEqual(each(lambda: x.__getstate__()), (None, {"a": 1}))

        class Own(Square):
            def __getstate__(self):
                return "own"

        self.assertEqual(each(lambda: Own(1).__getstate__()), "own")
        self.assertEqual(Own(1).__reduce_ex__(2)[2], "own")

    def test_a_hook_isn_t_asked_for_what_object_has(self):
        asked = []

        class Hook:
            def __getattr__(self, name):
                asked.append(name)
                raise AttributeError(name)

        x = Hook()
        for _ in range(N):
            x.__getstate__()
            x.__str__()
            x.__repr__()
            x.__format__("")
            x.__sizeof__()
            x.__dir__()
            x.__reduce_ex__(2)
        self.assertEqual([name for name in asked if name in dir(object)], [])
        self.assertEqual(vars(copy.copy(x)), {})


if __name__ == "__main__":
    unittest.main()
