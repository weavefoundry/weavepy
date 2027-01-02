"""pickle's dumps(), loads(), dump(), load() and its Pickler and Unpickler
objects over every kind of reduction.

The pickler written in Python is the reference: the bytes are the same, and
each loader reads what the other's dumper wrote."""

import collections
import copyreg
import dataclasses
import datetime
import decimal
import enum
import fractions
import functools
import io
import operator
import pathlib
import pickle
import re
import threading
import types
import unittest
import uuid


class Color(enum.Enum):
    RED = 1
    BLUE = 'x'


class Bits(enum.Flag):
    X = 1
    Y = 2


@dataclasses.dataclass
class Data:
    a: int
    b: list
    c: object = None


@dataclasses.dataclass(slots=True)
class SlotData:
    a: int
    b: list


class Reduced:
    def __init__(self, *a):
        self.a = a

    def __reduce__(self):
        return Reduced, self.a

    def __eq__(self, other):
        return self.a == other.a


class WithState:
    def __reduce__(self):
        return WithState, (), {'q': 1, 'z': [1, 2]}


class WithItems(list):
    def __reduce__(self):
        return WithItems, (), None, iter([1, 2, [3]]), iter([])


def set_state(o, state):
    o.__dict__.update(state)


class WithSetter:
    def __reduce__(self):
        return WithSetter, (), {'k': 1}, None, None, set_state


class OwnState:
    def __init__(self):
        self.x = 1
        self.y = [1]

    def __getstate__(self):
        return self.x, self.y

    def __setstate__(self, t):
        self.x, self.y = t


class NewArgs(tuple):
    def __new__(cls, a, b):
        return tuple.__new__(cls, (a, b))

    def __getnewargs__(self):
        return self[0], self[1]


class NewArgsEx:
    def __new__(cls, *, k):
        o = object.__new__(cls)
        o.k = k
        return o

    def __getnewargs_ex__(self):
        return (), {'k': self.k}


class List(list):
    pass


class Dict(dict):
    pass


class Int(int):
    pass


class Text(str):
    pass


class Outer:
    class Inner:
        def method(self):
            pass

    @staticmethod
    def plain():
        pass

    @classmethod
    def of_class(cls):
        return cls


Pair = collections.namedtuple('Pair', 'a b')


def function():
    pass


class Plain:
    def __init__(self, **k):
        self.__dict__.update(k)


class Slots:
    __slots__ = ('a', 'b')


def given(o, **state):
    o.__dict__.update(state)
    return o


def values():
    items = List([1, 2])
    items.x = 5
    entries = Dict(a=1)
    entries.y = [2]
    shared = (1, 't')
    slots = Slots()
    slots.a = [1]
    slots.b = 'b'
    return {
        'member': Color.RED,
        'members': [Color.RED, Color.BLUE, Color.RED],
        'flag': Bits.X | Bits.Y,
        'datetime': datetime.datetime(2020, 1, 2, 3, 4, 5),
        'aware': datetime.datetime(2020, 1, 2, tzinfo=datetime.timezone.utc),
        'zone': datetime.timezone(datetime.timedelta(hours=2), 'two'),
        'timedelta': datetime.timedelta(3),
        'decimal': decimal.Decimal('1.5'),
        'fraction': fractions.Fraction(1, 3),
        'counter': collections.Counter('aab'),
        'defaultdict': collections.defaultdict(list, {'a': [1]}),
        'deque': collections.deque([1, 2], 5),
        'ordered': collections.OrderedDict(a=1, b=Color.RED),
        'uuid': uuid.UUID(int=5),
        'partial': functools.partial(function, 1, k=2),
        'pattern': re.compile('a+'),
        'reduced': Reduced(1, 'a'),
        'state': given(WithState(), q=1, z=[1, 2]),
        'items': WithItems([1, 2, [3]]),
        'setter': given(WithSetter(), k=1),
        'own state': OwnState(),
        'new args': NewArgs(1, 2),
        'new args ex': NewArgsEx(k=4),
        'list': items,
        'dict': entries,
        'int': Int(4),
        'text': Text('q'),
        'class': Plain,
        'inner': Outer.Inner,
        'method': Outer.Inner.method,
        'static': Outer.plain,
        'class method': Outer.of_class,
        'function': function,
        'builtin': len,
        'getter': operator.itemgetter(1),
        'none type': type(None),
        'singletons': [..., NotImplemented, type(...), None, True],
        'sets': [set(), {1}, frozenset(), frozenset([5])],
        'bytearrays': [bytearray(b'abc'), bytearray()],
        'slots': slots,
        'big list': list(range(2500)) + [Color.RED],
        'big dict': {i: Color.BLUE for i in range(2100)},
        'batch': [Color.RED] + list(range(999)),
        'frames': ['x' * 70000, Color.RED, b'y' * 70000],
        'pair': Pair(1, 2),
        'data': Data(1, [2], Color.RED),
        'slot data': SlotData(1, [Color.RED]),
        'path': pathlib.PurePosixPath('/a/b'),
        'range': range(3),
        'slice': slice(1, 2),
        'complex': [1j, Color.RED],
        'error': ValueError('a', 1),
        'os error': OSError(2, 'x', 'f'),
        'namespace': types.SimpleNamespace(a=1, b=Color.RED),
        'shared': [shared, 'shared', shared, 'shared', Color.RED, shared],
        'types': [int, str, Color],
        'mix': [None, True, 1 << 70, -1 << 70, 1.5, b'q', 'q', (), (1,),
                (1, 2), (1, 2, 3), (1, 2, 3, 4), Color.RED],
    }


def outline(v):
    """What a value shows of itself, for comparing two copies."""
    if isinstance(v, (type, types.FunctionType, types.BuiltinFunctionType)):
        return v
    if isinstance(v, Slots):
        return v.a, v.b
    if isinstance(v, functools.partial):
        return v.func, v.args, v.keywords
    if type(v) in (list, List, WithItems):
        return type(v), [outline(x) for x in v], getattr(v, '__dict__', None)
    if type(v).__repr__ is object.__repr__:
        return type(v), v.__dict__
    return type(v), repr(v)


class Reductions(unittest.TestCase):
    def test_same_bytes_and_values(self):
        for proto in range(6):
            for name, value in values().items():
                with self.subTest(name=name, proto=proto):
                    try:
                        wanted = pickle._dumps(value, proto)
                    except TypeError as error:
                        # (__slots__ without __getstate__.)
                        self.assertLess(proto, 2)
                        with self.assertRaises(TypeError) as caught:
                            pickle.dumps(value, proto)
                        self.assertEqual(str(caught.exception), str(error))
                        continue
                    data = pickle.dumps(value, proto)
                    self.assertEqual(data, wanted)
                    if proto < 3:
                        self.assertEqual(
                            pickle.dumps(value, proto, fix_imports=False),
                            pickle._dumps(value, proto, fix_imports=False))
                    want = outline(value)
                    self.assertEqual(outline(pickle.loads(data)), want)
                    self.assertEqual(outline(pickle._loads(data)), want)

    def test_streams_and_objects(self):
        for name, value in values().items():
            with self.subTest(name=name):
                want = pickle.dumps(value)
                f = io.BytesIO()
                pickle.dump(value, f)
                pickle.dump([name], f)
                self.assertTrue(f.getvalue().startswith(want))
                f.seek(0)
                self.assertEqual(outline(pickle.load(f)), outline(value))
                self.assertEqual(pickle.load(f), [name])
                self.assertRaises(EOFError, pickle.load, f)

    def test_one_memo_for_a_pickler(self):
        value = [Color.RED, 'text']
        f = io.BytesIO()
        p = pickle.Pickler(f, 4)
        p.dump(value)
        first = f.tell()
        p.dump(value)
        self.assertLess(f.tell() - first, first)
        f.seek(0)
        u = pickle.Unpickler(f)
        one = u.load()
        self.assertIs(u.load(), one)
        p.clear_memo()
        at = f.seek(0, 2)
        p.dump(value)
        self.assertEqual(f.tell() - at, first)

    def test_one_memo_at_every_protocol(self):
        value = [Color.RED, 'text', function, {1: Plain(a=1)}, {2}]
        for proto in range(6):
            f = io.BytesIO()
            g = io.BytesIO()
            p, q = pickle.Pickler(f, proto), pickle._Pickler(g, proto)
            for item in (value, value[0], [value, value[3]], Color.BLUE):
                p.dump(item)
                q.dump(item)
                self.assertEqual(f.getvalue(), g.getvalue())

    def test_cycles_at_every_protocol(self):
        items = []
        items.append(items)
        entries = {}
        entries[1] = entries
        node = Plain()
        node.me = node
        pair = ([],)
        pair[0].append(pair)
        many = ([], 1, 2, 3)
        many[0].append(many)
        holder = Plain()
        holder.members = {holder}
        for proto in range(6):
            for value in (items, entries, node, pair, many, holder):
                data = pickle.dumps(value, proto)
                self.assertEqual(data, pickle._dumps(value, proto))
            r = pickle.loads(pickle.dumps(pair, proto))
            self.assertIs(r[0][0], r)
            r = pickle.loads(pickle.dumps(many, proto))
            self.assertIs(r[0][0], r)

    def test_cycles(self):
        items = []
        items.append(items)
        r = pickle.loads(pickle.dumps(items))
        self.assertIs(r[0], r)
        node = Plain()
        node.me = node
        node.others = [node, Color.RED]
        r = pickle.loads(pickle.dumps(node))
        self.assertIs(r.me, r)
        self.assertIs(r.others[0], r)
        pair = ([],)
        pair[0].append(pair)
        r = pickle.loads(pickle.dumps(pair))
        self.assertIs(r[0][0], r)
        members = set()
        node = Plain(holder=members)
        members.add(node)
        r = pickle.loads(pickle.dumps(members))
        self.assertIs(next(iter(r)).holder, r)

    def test_tables_and_hooks(self):
        def reduce_plain(o):
            return Reduced, ('table', o.a)

        f = io.BytesIO()
        p = pickle.Pickler(f)
        p.dispatch_table = {Plain: reduce_plain}
        p.dump([Plain(a=1), Color.RED])
        self.assertEqual(pickle.loads(f.getvalue()),
                         [Reduced('table', 1), Color.RED])
        copyreg.pickle(Plain, reduce_plain)
        try:
            self.assertEqual(pickle.loads(pickle.dumps(Plain(a=2))),
                             Reduced('table', 2))
        finally:
            del copyreg.dispatch_table[Plain]
        self.assertEqual(pickle.loads(pickle.dumps(Plain(a=2))).a, 2)

        class Overriding(pickle.Pickler):
            def reducer_override(self, o):
                if o is function:
                    return Reduced, ('override',)
                return NotImplemented

        f = io.BytesIO()
        Overriding(f).dump([function, Outer.plain, Color.BLUE])
        self.assertEqual(pickle.loads(f.getvalue()),
                         [Reduced('override'), Outer.plain, Color.BLUE])

        class Persistent(pickle.Pickler):
            def persistent_id(self, o):
                return ('id', o.a) if isinstance(o, Plain) else None

        class Resolving(pickle.Unpickler):
            def persistent_load(self, pid):
                return pid

            def find_class(self, module, name):
                if name == 'Color':
                    return str
                return super().find_class(module, name)

        f = io.BytesIO()
        Persistent(f).dump([Plain(a=7), Color.BLUE, Reduced(1)])
        f.seek(0)
        self.assertEqual(Resolving(f).load(), [('id', 7), 'x', Reduced(1)])


class Refusals(unittest.TestCase):
    def fails(self, value, error, text, notes=None):
        for proto in range(6):
            with self.assertRaises(error) as caught:
                pickle.dumps(value, proto)
            self.assertIn(text, str(caught.exception))
            if notes is not None:
                self.assertEqual(caught.exception.__notes__, notes)

    def test_what_has_no_pickle(self):
        def local():
            pass

        self.fails(threading.Lock(), TypeError, 'cannot pickle')
        self.fails(threading.RLock(), TypeError, 'cannot pickle')
        self.fails((i for i in ()), TypeError, "cannot pickle 'generator'")
        self.fails(pickle, TypeError, "cannot pickle 'module'")
        self.fails(memoryview(b'a'), TypeError, 'memoryview')
        self.fails({}.keys(), TypeError, "cannot pickle 'dict_keys'")
        self.fails(lambda: 0, pickle.PicklingError, '<lambda>')
        self.fails(local, pickle.PicklingError, 'local')

    def test_notes_say_where(self):
        self.fails([1, {'k': (2, lambda: 0)}], pickle.PicklingError, '',
                   ['when serializing tuple item 1',
                    "when serializing dict item 'k'",
                    'when serializing list item 1'])

    def test_bad_reductions(self):
        def case(result):
            class Bad:
                def __reduce__(self):
                    return result
            return Bad()

        for result, text in (
                (5, 'must return a string or tuple'),
                ((1,), 'tuple returned by __reduce__ must contain 2 through 6'),
                ((1, 2), 'first item of the tuple returned by __reduce__ must be callable'),
                ((len, 2), 'second item of the tuple returned by __reduce__ must be a tuple'),
                ((len, (), None, 5), 'fourth item of the tuple returned by __reduce__ must be an iterator'),
                ((len, (), None, None, 5), 'fifth item of the tuple returned by __reduce__ must be an iterator'),
                ((len, (), None, None, None, 5), 'sixth item of the tuple returned by __reduce__ must be callable')):
            with self.subTest(result=result):
                self.fails(case(result), pickle.PicklingError, text)

    def test_errors_pass_through(self):
        class Raises:
            def __reduce__(self):
                raise ZeroDivisionError('z')

        self.fails([Raises()], ZeroDivisionError, 'z')

    def test_names_no_protocol_spells(self):
        import sys
        import types
        for protocol, name in ((0, 'caf\xe9'), (1, 'caf\xe9'),
                               (2, 'caf\xe9'), (3, 'x\udbff')):
            for where in ('module', 'global')[:1 if protocol == 3 else 2]:
                with self.subTest(protocol=protocol, where=where):
                    def obj():
                        pass
                    module = name if where == 'module' else 'plain_name'
                    obj.__module__ = module
                    obj.__qualname__ = obj.__name__ = (
                        name if where == 'global' else 'obj')
                    sys.modules[module] = types.SimpleNamespace(
                        **{obj.__name__: obj})
                    try:
                        with self.assertRaises(pickle.PicklingError) as cm:
                            pickle.dumps(obj, protocol)
                    finally:
                        del sys.modules[module]
                    self.assertEqual(
                        str(cm.exception),
                        "can't pickle %s identifier %r using pickle "
                        "protocol %d" % (where, name, protocol))
                    why = cm.exception.__context__
                    self.assertIs(type(why), UnicodeEncodeError)
                    self.assertEqual(
                        (why.encoding, why.object, why.start, why.end),
                        ('utf-8' if protocol == 3 else 'ascii', name,
                         len(name) - 1, len(name)))
                    self.assertIsNone(cm.exception.__cause__)

    def test_streams_that_end_early(self):
        for name in ('mix', 'data', 'ordered', 'aware'):
            data = pickle.dumps(values()[name])
            for end in range(len(data)):
                with self.subTest(name=name, end=end):
                    with self.assertRaises((EOFError, pickle.UnpicklingError)):
                        pickle.loads(data[:end])

    def test_streams_with_faults(self):
        for data, error in (
                (b'\x80\x04cnomod_x\nx\n.', ModuleNotFoundError),
                (b'\x80\x04cbuiltins\nnope\n.', AttributeError),
                (b'\x80\x04cbuiltins\nlen\nK\x01R.', TypeError),
                (b'\x80\x04K\x01K\x02\x93.', pickle.UnpicklingError),
                (b'\x80\x04h\x00.', pickle.UnpicklingError),
                (b'\x80\x04.', pickle.UnpicklingError),
                (b'\x80\x04a.', pickle.UnpicklingError),
                (b'\x80\x04}]K\x01s.', TypeError)):
            with self.subTest(data=data):
                self.assertRaises(error, pickle.loads, data)


if __name__ == '__main__':
    unittest.main()
