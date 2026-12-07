"""Pickles of protocols 0 to 3: `dumps`, `dump` and `Pickler` objects write
the bytes CPython's C pickler writes (the digests below were made with it),
and `loads`, `load` and `Unpickler` objects read those streams, streams
other picklers wrote (Python 2's, `pickletools.optimize`'s, hand-written
ones) and broken ones as the C unpickler does, with every hook (`find_class`,
`persistent_id`, `dispatch_table`, `reducer_override`, `copyreg`, the
helpers a stream names) still in charge."""
import collections
import copyreg
import hashlib
import io
import math
import os
import pickle
import pickletools
import struct
import tempfile
import unittest

OLD = (0, 1, 2, 3)


class Point:
    def __init__(self, x, y):
        self.x = x
        self.y = y

    def __eq__(self, other):
        return type(other) is Point and vars(self) == vars(other)


class Slotted:
    __slots__ = ("a", "b")

    def __init__(self, a, b):
        self.a = a
        self.b = b

    def __eq__(self, other):
        return type(other) is Slotted and (self.a, self.b) == (other.a, other.b)


class Empty:
    def __eq__(self, other):
        return type(other) is Empty


class WithState:
    def __init__(self, v):
        self.v = v
        self.cache = object()

    def __getstate__(self):
        return {"v": self.v, "saved": True}

    def __setstate__(self, state):
        self.v = state["v"]
        self.restored = state["saved"]

    def __eq__(self, other):
        return type(other) is WithState and self.v == other.v


class Reduced:
    def __init__(self, v):
        self.v = v

    def __reduce__(self):
        return (Reduced, (self.v,))

    def __eq__(self, other):
        return type(other) is Reduced and self.v == other.v


class ListChild(list):
    def __eq__(self, other):
        return type(other) is ListChild and list.__eq__(self, other)


def small_values():
    shared = [1, 2]
    text = "shared text"
    data = bytes(b"shared bytes")
    point = Point(1, "two")
    return {
        "none": None,
        "bools": [True, False],
        "ints": [0, 1, 255, 256, 65535, 65536, -1, -256, 2**31 - 1, 2**31,
                 -2**31, -2**31 - 1, 2**63, -2**63, 2**100, -2**100],
        "floats": [0.0, -0.0, 1.5, 1e300, -1e-300, float("inf"),
                   float("-inf"), 1e16, 1e-5, 5e-324],
        "strs": ["", "a", "x" * 255, "y" * 256, "caf\xe9", "中文",
                 "\U0001f600", "back\\slash", "new\nline", "nul\x00",
                 "\r\x1a", "\\u0041", "\xffĀ￿\U00010000"],
        "bytes": [b"", b"a", bytes([200]), bytes([200]), b"x" * 255,
                  b"y" * 256, b"\x00\xff", data, data],
        "tuples": [(), (1,), (1, 2), (1, 2, 3), (1, 2, 3, 4), ((), ((),))],
        "lists": [[], [1], [1, 2], [[]], [[1], [2, [3]]]],
        "dicts": [{}, {"a": 1}, {"a": 1, "b": 2}, {1: {2: {3: {}}}},
                  {(1, 2): [3]}],
        "keys": {None: 1, True: 2, 3: 4, "s": 5, b"b": 6, 2.5: 7, (1, 2): 8},
        "shared": [shared, shared, text, text, (shared, text), (shared, text)],
        "instance": point,
        "instances": [point, point, {"p": point}, Point(point, [Empty()])],
        "empty": [Empty(), Empty()],
        "globals": [Point, len, range, collections.OrderedDict],
        "reduced": [Reduced([1, 2]), range(3), 1 + 2j, {1, 2},
                    frozenset([1]), bytearray(b"abc"),
                    collections.OrderedDict(a=1)],
        "state": WithState([1]),
        "list_child": ListChild([1, 2]),
    }


def large_values():
    return {
        "list999": list(range(999)),
        "list1000": list(range(1000)),
        "list1001": list(range(1001)),
        "list2001": list(range(2001)),
        "dict999": dict.fromkeys(range(999)),
        "dict1000": dict.fromkeys(range(1000)),
        "dict1001": dict.fromkeys(range(1001)),
        "dict2000": dict.fromkeys(range(2000)),
        "memo300": ["s%d" % i for i in range(300)],
        "long_text": "z" * 70000,
        "long_bytes": b"q" * 70000,
        "points": [Point(i, [i]) for i in range(300)],
    }


def slot_values():
    # (The default reduction of a class with `__slots__` needs protocol 2.)
    return {
        "slotted": Slotted(1, "b"),
        "slotteds": [Slotted(i, Point(i, None)) for i in range(4)],
    }


def named(module):
    """Bytes with this module's name where the reference pickles, made in
    a module named `__main__`, hold that name."""
    def fix(data):
        return data.replace(b"c__main__\n", b"c" + module.encode() + b"\n")
    return fix


# Made with CPython 3.14's C pickler and unpickler.
EXPECTED = {
    'none/0': '8b1663da576e3578',
    'bools/0': '77998488d1d76604',
    'ints/0': '77f60ef723357a99',
    'floats/0': 'dad744737f15ec7f',
    'strs/0': '028c7f14baa51f18',
    'bytes/0': '07c716390a1da9c2',
    'tuples/0': '62dbe40ef5dd0d38',
    'lists/0': '780b260abdba242f',
    'dicts/0': '46077ab96f333964',
    'keys/0': '7b4865bb6c2b9b71',
    'shared/0': '3ac2f566c2a241f4',
    'instance/0': '964456005946e763',
    'instances/0': 'b11aee0fc0119695',
    'empty/0': '7fd35a3ef4384f0e',
    'globals/0': '634bb62127652a36',
    'reduced/0': '7ba76ea4c6d045d5',
    'state/0': 'b259856dc0a9e0b5',
    'list_child/0': '5469086aae1185ec',
    'list999/0': '15bb31ca88f7065a',
    'list1000/0': 'ada437f587c76668',
    'list1001/0': '6cb34e0796fd04d7',
    'list2001/0': 'ac05e5094479e1a0',
    'dict999/0': '384bd57c25970395',
    'dict1000/0': '7950cb91dc480e30',
    'dict1001/0': 'a755644d177b0d43',
    'dict2000/0': 'd1651f90c7ceece9',
    'memo300/0': '5fcc9afbb07f4e8f',
    'long_text/0': '4a4ad63f341ce33a',
    'long_bytes/0': '9809aa9fc4cce59c',
    'points/0': '919affe1b4a7ae85',
    'none/1': '8b1663da576e3578',
    'bools/1': '60664fa2bbf18d44',
    'ints/1': '86adf4d4fc4ad89f',
    'floats/1': 'a6c778070f6f3414',
    'strs/1': '64aa4cf49dfb285d',
    'bytes/1': 'f8e62dfb4e27782b',
    'tuples/1': 'c29ac6d10d3cbcdd',
    'lists/1': '1cee0d50d4db7248',
    'dicts/1': 'eccfbc6a3f793ab0',
    'keys/1': '6070a4602b82cd3a',
    'shared/1': '14c46c5fa71aa547',
    'instance/1': '06d3a945bde8e5b5',
    'instances/1': '4174017c7813d018',
    'empty/1': '17576be178699180',
    'globals/1': '248570452232228c',
    'reduced/1': '711e67e72dddff1b',
    'state/1': 'e087e0773e9351ce',
    'list_child/1': '82944699ce9e3135',
    'list999/1': '75a91b04d298ef51',
    'list1000/1': 'f57ba4a094191eb9',
    'list1001/1': 'ff5e17bb325bbe3c',
    'list2001/1': '6ce5ee4e000291fe',
    'dict999/1': '339c1261a2bafe8f',
    'dict1000/1': '9cf8bda2441c38dc',
    'dict1001/1': 'ab6b94444ea30a20',
    'dict2000/1': 'dba3f435cc275370',
    'memo300/1': 'a405d8f2252b8195',
    'long_text/1': '56bbc71aac3d49bb',
    'long_bytes/1': '4ef147779a40598d',
    'points/1': '1fa211a4a246aa7d',
    'none/2': 'e71559db7df35982',
    'bools/2': 'd6bc478c9a5a3338',
    'ints/2': 'f463a07707fa4967',
    'floats/2': '205d4d8a6a78017b',
    'strs/2': '0b932dab088a48de',
    'bytes/2': '33bbfc2b1634d98e',
    'tuples/2': 'd5d26e2ee3177778',
    'lists/2': 'ea47a7118f3e3c2e',
    'dicts/2': 'd7ef5c371f8456a4',
    'keys/2': '2c5d2766b205fce5',
    'shared/2': 'afccd16172ae99ee',
    'instance/2': '6de884ef50527490',
    'instances/2': '7925e5f04c3ae48e',
    'empty/2': 'ae1f21c4b0ad8f4c',
    'globals/2': '239a8b9e1c055f57',
    'reduced/2': 'b3368ca129470f74',
    'state/2': 'dbe1b3b4268d7535',
    'list_child/2': 'd2f6cea7acacc433',
    'list999/2': '574784f256dcc22b',
    'list1000/2': '0938ccfe2af9f970',
    'list1001/2': 'ce66e289147d5c09',
    'list2001/2': 'd401755777127c22',
    'dict999/2': '27d9a198a15fc79b',
    'dict1000/2': 'c1e26b51445ea159',
    'dict1001/2': 'd83b111763c6168f',
    'dict2000/2': 'fe9b00bcfa869c66',
    'memo300/2': '8d4b4afd2dbdda83',
    'long_text/2': 'dd0ddc70ba379719',
    'long_bytes/2': 'b0bcac6db360839c',
    'points/2': '38928d829cd6bca7',
    'slotted/2': 'cf56c59cde015713',
    'slotteds/2': '0fd48c40baf8eb22',
    'none/3': '4f3fc348a818941a',
    'bools/3': 'cf36313458a62f33',
    'ints/3': 'f63409f2d0fc965b',
    'floats/3': 'd2fbf97fbd3dc134',
    'strs/3': '22707f444ce28e5d',
    'bytes/3': '8451ac6c2c8ba570',
    'tuples/3': '6b5e1b192b270fac',
    'lists/3': 'b1550e69a5ef8b9b',
    'dicts/3': '66c7f3da02eef82b',
    'keys/3': '3836f8aadc40a8cc',
    'shared/3': 'd593bb3384918edb',
    'instance/3': '3d90ba7c1c18113a',
    'instances/3': 'b8a0748895610ac8',
    'empty/3': 'b901d227aea49829',
    'globals/3': '83f637f5b0e97fd6',
    'reduced/3': '420db76108a7753c',
    'state/3': '5b27d2dce0e02935',
    'list_child/3': 'bf5dcb841d6dcd00',
    'list999/3': '4b355b7456ed340d',
    'list1000/3': '41386e1dcf6ea923',
    'list1001/3': 'ce0b9982c4bae73c',
    'list2001/3': 'f35684b7ba610a1b',
    'dict999/3': 'fce98330068e3435',
    'dict1000/3': 'dc5bd805f5463d6d',
    'dict1001/3': '63e14c126bf98b50',
    'dict2000/3': '794afe996ad88a91',
    'memo300/3': '4b6bd3c31154489a',
    'long_text/3': '25eade5d85d2c4de',
    'long_bytes/3': '1e9c02f9247351ac',
    'points/3': '8eb07742b3943ef6',
    'slotted/3': '8d24abd3831262ee',
    'slotteds/3': '2a8e0f45716ed012',
    'globals/0nf': '3ae29fb8c64dde8b',
    'reduced/0nf': '3a0a4fc55dbef329',
    'instance/0nf': '0e479fc6c64cf818',
    'bytes/0nf': 'aa62b241e87664c6',
    'globals/1nf': 'cbe57c7edc9705bb',
    'reduced/1nf': '5aafca216e5cfcb7',
    'instance/1nf': 'da32e61dbde783d5',
    'bytes/1nf': '4e165488f79b1fa3',
    'globals/2nf': '26132cdf9cd756cd',
    'reduced/2nf': '2f32359aab5be839',
    'instance/2nf': '6de884ef50527490',
    'bytes/2nf': '386fdcfeed21dbdc',
    'memo-second/0': 'd3c7fc878bc9043e',
    'cuts-ints/0': 'b2a534b24cf9ae0f',
    'cuts-strs/0': 'd3e92edb7bf8e3c9',
    'cuts-instances/0': '5f97f70590c3c3c8',
    'cuts-reduced/0': '79a9f886d75b39d9',
    'cuts-keys/0': 'd3056f4577d4824c',
    'find_class/0': "[('copy_reg', '_reconstructor'), ('__main__', 'Point'), ('__builtin__', 'object'), ('_codecs', 'encode'), ('__builtin__', 'xrange')]",
    'memo-second/1': 'b38e4701fca63ec9',
    'cuts-ints/1': 'b274b758cd3d4a80',
    'cuts-strs/1': '13dbe2e134ba2071',
    'cuts-instances/1': 'b5a1ef54071cd4f3',
    'cuts-reduced/1': '63a94379e3ce33fa',
    'cuts-keys/1': '50cf691938732514',
    'find_class/1': "[('copy_reg', '_reconstructor'), ('__main__', 'Point'), ('__builtin__', 'object'), ('_codecs', 'encode'), ('__builtin__', 'xrange')]",
    'memo-second/2': '4f2807d66c2b1b51',
    'cuts-ints/2': '2b6bdfddcf4b04d4',
    'cuts-strs/2': '00ff10e100374884',
    'cuts-instances/2': 'd8e904aea82bfd3e',
    'cuts-reduced/2': '26e45a82e29b29f5',
    'cuts-keys/2': '42a05560ae6781d6',
    'find_class/2': "[('__main__', 'Point'), ('_codecs', 'encode'), ('__builtin__', 'xrange')]",
    'memo-second/3': '6a25788202d28b7d',
    'cuts-ints/3': '2b6bdfddcf4b04d4',
    'cuts-strs/3': '00ff10e100374884',
    'cuts-instances/3': 'd8e904aea82bfd3e',
    'cuts-reduced/3': '261f51567ebcb6da',
    'cuts-keys/3': '9c2439e475fa84da',
    'find_class/3': "[('__main__', 'Point'), ('builtins', 'range')]",
    'bad/67370a2e': 'UnpicklingError',
    'bad/68072e': 'UnpicklingError',
    'bad/6a070000002e': 'UnpicklingError',
    'bad/4931780a2e': 'ValueError',
    'bad/466f6e650a2e': 'ValueError',
    'bad/4c3132610a2e': 'ValueError',
    'bad/636e6f737563686d6f64756c655f780a6e616d650a2e': 'ModuleNotFoundError',
    'bad/636275696c74696e730a6e6f737563686e616d655f780a2e': 'AttributeError',
    'bad/49310a522e': 'UnpicklingError',
    'bad/742e': 'UnpicklingError',
    'bad/612e': 'UnpicklingError',
    'bad/2849310a732e': 'UnpicklingError',
    'bad/49310a622e': 'UnpicklingError',
    'bad/565c7531320a2e': 'UnicodeDecodeError',
    'bad/70300a2e': 'UnpicklingError',
    'bad/67780a2e': 'ValueError',
    'bad/80064e2e': 'ValueError',
    'bad/8002952e': 'UnpicklingError',
    'bad/': 'EOFError',
}


def digest(data):
    return hashlib.sha256(data).hexdigest()[:16]


def reference(data):
    """`data` as a module named `__main__` would have pickled it."""
    return data.replace(b"c" + __name__.encode() + b"\n", b"c__main__\n")


def cases(proto):
    out = dict(small_values())
    out.update(large_values())
    if proto >= 2:
        out.update(slot_values())
    return out


def same(a, b):
    if isinstance(a, float) and isinstance(b, float):
        return struct.pack(">d", a) == struct.pack(">d", b)
    if type(a) is not type(b):
        return False
    if isinstance(a, (list, tuple)) and type(a) in (list, tuple):
        return len(a) == len(b) and all(map(same, a, b))
    return a == b


class OnlyRead:
    """A file with nothing but `read` and `readline`."""

    def __init__(self, data):
        self.data = data
        self.pos = 0

    def read(self, n=-1):
        if n is None or n < 0:
            n = len(self.data) - self.pos
        out = self.data[self.pos:self.pos + n]
        self.pos += len(out)
        return out

    def readline(self):
        i = self.data.find(b"\n", self.pos)
        end = len(self.data) if i < 0 else i + 1
        out = self.data[self.pos:end]
        self.pos = end
        return out


class ReferenceBytes(unittest.TestCase):
    def test_dumps_writes_the_c_picklers_bytes(self):
        for proto in OLD:
            for name, value in cases(proto).items():
                with self.subTest(name=name, proto=proto):
                    got = digest(reference(pickle.dumps(value, proto)))
                    self.assertEqual(got, EXPECTED["%s/%d" % (name, proto)])

    def test_without_fix_imports(self):
        for proto in (0, 1, 2):
            for name in ("globals", "reduced", "instance", "bytes"):
                value = small_values()[name]
                with self.subTest(name=name, proto=proto):
                    data = pickle.dumps(value, proto, fix_imports=False)
                    self.assertEqual(digest(reference(data)),
                                     EXPECTED["%s/%dnf" % (name, proto)])
                    self.assertTrue(same(pickle.loads(data), value))
                    self.assertTrue(
                        same(pickle.loads(data, fix_imports=False), value))

    def test_files_and_pickler_objects_write_the_same(self):
        for proto in OLD:
            for name, value in cases(proto).items():
                with self.subTest(name=name, proto=proto):
                    data = pickle.dumps(value, proto)
                    f = io.BytesIO()
                    pickle.dump(value, f, proto)
                    self.assertEqual(f.getvalue(), data)
                    f = io.BytesIO()
                    pickle.Pickler(f, proto).dump(value)
                    self.assertEqual(f.getvalue(), data)
                    f = io.BytesIO()
                    p = pickle.Pickler(f, protocol=proto, fix_imports=False)
                    p.dump(value)
                    self.assertEqual(
                        f.getvalue(),
                        pickle.dumps(value, proto, fix_imports=False))

    def test_one_write_per_dump(self):
        # (No frames below protocol 4: a dump is one write.)
        class Sink:
            def __init__(self):
                self.sizes = []

            def write(self, data):
                self.sizes.append(len(data))

        for proto in OLD:
            value = large_values()["long_bytes"] if proto >= 3 else "t" * 70000
            sink = Sink()
            pickle.dump([1, value, 2], sink, proto)
            self.assertEqual(sum(sink.sizes),
                             len(pickle.dumps([1, value, 2], proto)))

    def test_pickler_memo_across_dumps(self):
        for proto in OLD:
            shared = ["shared", Point(1, 2)]
            f = io.BytesIO()
            p = pickle.Pickler(f, proto)
            p.dump(shared)
            first = f.tell()
            p.dump([shared, shared[1]])
            self.assertEqual(digest(reference(f.getvalue()[first:])),
                             EXPECTED["memo-second/%d" % proto])
            f.seek(0)
            u = pickle.Unpickler(f)
            a = u.load()
            b = u.load()
            self.assertIs(b[0], a)
            self.assertIs(b[1], a[1])

    def test_nan_takes_the_canonical_bits(self):
        nan = float("nan")
        for proto in (1, 2, 3, 4, 5):
            data = pickle.dumps([nan, -nan], proto)
            self.assertIn(b"G\x7f\xf8\x00\x00\x00\x00\x00\x00", data)
            self.assertIn(b"G\xff\xf8\x00\x00\x00\x00\x00\x00", data)
            a, b = pickle.loads(data)
            self.assertTrue(math.isnan(a) and math.isnan(b))
            self.assertEqual(math.copysign(1, a), 1)
            self.assertEqual(math.copysign(1, b), -1)
            self.assertEqual(struct.pack(">d", a), struct.pack(">d", nan))
        self.assertEqual(pickle.dumps(nan, 0), b"Fnan\n.")
        self.assertTrue(math.isnan(pickle.loads(b"Fnan\n.")))


class RoundTrips(unittest.TestCase):
    def check(self, value, back):
        self.assertTrue(same(back, value), (value, back))

    def test_every_entry_point(self):
        for proto in OLD:
            for name, value in cases(proto).items():
                with self.subTest(name=name, proto=proto):
                    data = pickle.dumps(value, proto)
                    self.check(value, pickle.loads(data))
                    self.check(value, pickle.loads(bytearray(data)))
                    f = io.BytesIO(data + b"tail")
                    self.check(value, pickle.load(f))
                    self.assertEqual(f.read(), b"tail")
                    f = io.BytesIO(data + data)
                    u = pickle.Unpickler(f)
                    self.check(value, u.load())
                    self.check(value, u.load())
                    self.assertRaises(EOFError, u.load)
                    f = OnlyRead(data + b"tail")
                    self.check(value, pickle.load(f))
                    self.assertEqual(f.read(), b"tail")

    def test_shared_objects_stay_shared(self):
        for proto in OLD:
            back = pickle.loads(pickle.dumps(small_values()["shared"], proto))
            self.assertIs(back[0], back[1])
            self.assertIs(back[4][0], back[0])
            self.assertIs(back[5][0], back[0])
            back = pickle.loads(
                pickle.dumps(small_values()["instances"], proto))
            self.assertIs(back[0], back[1])
            self.assertIs(back[2]["p"], back[0])
            self.assertIs(back[3].x, back[0])

    def test_recursive_structures(self):
        for proto in OLD:
            a = [1]
            a.append(a)
            back = pickle.loads(pickle.dumps(a, proto))
            self.assertIs(back[1], back)
            d = {}
            d["self"] = d
            back = pickle.loads(pickle.dumps(d, proto))
            self.assertIs(back["self"], back)
            p = Point(1, None)
            p.y = [p]
            back = pickle.loads(pickle.dumps(p, proto))
            self.assertIs(back.y[0], back)
            t = ([],)
            t[0].append(t)
            back = pickle.loads(pickle.dumps(t, proto))
            self.assertIs(back[0][0], back)

    def test_state_hooks_run(self):
        for proto in OLD:
            back = pickle.loads(pickle.dumps(WithState([1, 2]), proto))
            self.assertEqual(back.v, [1, 2])
            self.assertIs(back.restored, True)
            self.assertFalse(hasattr(back, "cache"))

    def test_real_files(self):
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "old.pickle")
            for proto in OLD:
                values = list(cases(proto).values())
                with open(path, "wb") as f:
                    for value in values:
                        pickle.dump(value, f, proto)
                    f.write(b"end")
                with open(path, "rb") as f:
                    for value in values:
                        self.check(value, pickle.load(f))
                    self.assertEqual(f.read(), b"end")
                with open(path, "rb", buffering=0) as f:
                    u = pickle.Unpickler(f)
                    for value in values:
                        self.check(value, u.load())
                    self.assertEqual(f.read(), b"end")

    def test_optimized_streams(self):
        # (No PUT but the ones a GET reads: memo slots out of step.)
        for proto in OLD:
            for name, value in cases(proto).items():
                with self.subTest(name=name, proto=proto):
                    data = pickletools.optimize(pickle.dumps(value, proto))
                    self.check(value, pickle.loads(data))
                    f = io.BytesIO(data + b"!")
                    self.check(value, pickle.Unpickler(f).load())
                    self.assertEqual(f.read(), b"!")

    def test_many_round_trips(self):
        def run(n):
            bad = 0
            point = Point([1, 2.5], {"k": (None, True, b"b")})
            for i in range(n):
                proto = i & 3
                value = [i, str(i), point, (i, -i, 2**70 + i)]
                back = pickle.loads(pickle.dumps(value, proto))
                if back != value or back[2] is point:
                    bad += 1
            return bad

        self.assertEqual(run(4000), 0)


class HandWritten(unittest.TestCase):
    def test_python_2_streams(self):
        loads = pickle.loads
        self.assertEqual(loads(b"(lp0\nI1\naS'abc'\np1\na."), [1, "abc"])
        self.assertEqual(loads(b"(lp0\nI1\naS'abc'\np1\na.", encoding="bytes"),
                         [1, b"abc"])
        self.assertEqual(loads(b"U\x03abcq\x00."), "abc")
        self.assertEqual(loads(b"U\x03ab\xe9q\x00.", encoding="latin-1"),
                         "ab\xe9")
        self.assertRaises(UnicodeDecodeError, loads, b"U\x03ab\xe9q\x00.")
        self.assertEqual(loads(b"c__builtin__\nxrange\n(I0\nI3\nI1\ntR."),
                         range(0, 3))
        self.assertRaises(ImportError, loads,
                          b"c__builtin__\nxrange\n(I0\nI3\nI1\ntR.",
                          fix_imports=False)
        self.assertEqual(loads(b"c__builtin__\nset\n((lI1\naI2\natR."), {1, 2})
        self.assertIs(loads(b"ccopy_reg\n_reconstructor\n."),
                      copyreg._reconstructor)
        self.assertEqual(loads(b"L123L\n."), 123)
        self.assertEqual(loads(b"L-123\n."), -123)
        self.assertIs(loads(b"I01\n."), True)
        self.assertIs(loads(b"I00\n."), False)
        self.assertEqual(loads(b"I1\n."), 1)
        self.assertEqual(loads(b"I-99999999999999999999\n."), -10**20 + 1)
        self.assertEqual(loads(b"F1.5\n."), 1.5)
        self.assertEqual(loads(b"F-1e+300\n."), -1e300)
        self.assertEqual(loads(b"Vcaf\xe9\\u4e2d\n."), "caf\xe9中")

    def test_memo_slots_out_of_step(self):
        back = pickle.loads(b"((lp5\nI1\nag5\nt.")
        self.assertEqual(back, ([1], [1]))
        self.assertIs(back[0], back[1])
        back = pickle.loads(b"(]q\x07K\x01ah\x07t.")
        self.assertIs(back[0], back[1])
        back = pickle.loads(b"(]r\x07\x00\x01\x00K\x01aj\x07\x00\x01\x00t.")
        self.assertIs(back[0], back[1])
        # A slot written twice holds the later object.
        self.assertEqual(pickle.loads(b"(K\x01q\x00K\x02q\x00h\x00t."),
                         (1, 2, 2))

    def test_inst_and_obj(self):
        mod = __name__.encode()
        back = pickle.loads(
            b"(i" + mod + b"\nEmpty\np0\n(dp1\nVx\nI1\nsb.")
        self.assertIs(type(back), Empty)
        self.assertEqual(back.x, 1)
        back = pickle.loads(
            b"(c" + mod + b"\nPoint\nI1\nI2\no.")
        self.assertEqual(back, Point(1, 2))

    def test_broken_streams_report_as_the_c_unpickler_does(self):
        for proto in OLD:
            for name in ("ints", "strs", "instances", "reduced", "keys"):
                data = pickle.dumps(small_values()[name], proto)
                seen = []
                for cut in range(len(data)):
                    try:
                        pickle.loads(data[:cut])
                    except Exception as exc:
                        seen.append(type(exc).__name__)
                    else:
                        seen.append("value")
                with self.subTest(name=name, proto=proto):
                    self.assertEqual(digest(",".join(seen).encode()),
                                     EXPECTED["cuts-%s/%d" % (name, proto)])
        for data in (b"g7\n.", b"h\x07.", b"j\x07\x00\x00\x00.", b"I1x\n.",
                     b"Fone\n.", b"L12a\n.", b"cnosuchmodule_x\nname\n.",
                     b"cbuiltins\nnosuchname_x\n.", b"I1\nR.", b"t.", b"a.",
                     b"(I1\ns.", b"I1\nb.", b"V\\u12\n.", b"p0\n.", b"gx\n.",
                     b"\x80\x06N.", b"\x80\x02\x95.", b""):
            with self.subTest(data=data):
                try:
                    pickle.loads(data)
                except Exception as exc:
                    got = type(exc).__name__
                else:
                    got = "value"
                self.assertEqual(got, EXPECTED["bad/" + data.hex()])


class Hooks(unittest.TestCase):
    def test_find_class_sees_every_global(self):
        calls = []

        class Recording(pickle.Unpickler):
            def find_class(self, module, name):
                calls.append((module, name))
                return super().find_class(module, name)

        mod = __name__
        for proto in OLD:
            del calls[:]
            data = pickle.dumps([Point(1, b"b"), Point(2, range(2))], proto)
            back = Recording(io.BytesIO(data)).load()
            self.assertEqual(back, [Point(1, b"b"), Point(2, range(2))])
            got = [(m.replace(mod, "__main__"), n) for m, n in calls]
            self.assertEqual(repr(got), EXPECTED["find_class/%d" % proto])

    def test_restricting_unpickler(self):
        class Safe(pickle.Unpickler):
            def find_class(self, module, name):
                raise pickle.UnpicklingError("forbidden: %s.%s" % (module, name))

        for proto in OLD:
            for value in (Point(1, 2), b"bytes" if proto < 3 else len, len):
                data = pickle.dumps(value, proto)
                with self.assertRaises(pickle.UnpicklingError):
                    Safe(io.BytesIO(data)).load()
            self.assertEqual(Safe(io.BytesIO(pickle.dumps([1, "a"], proto))).load(),
                             [1, "a"])

    def test_replaced_helpers_are_called(self):
        import _codecs
        seen = []
        real_recon = copyreg._reconstructor
        real_encode = _codecs.encode

        def recon(cls, base, state):
            seen.append(("recon", cls.__name__))
            return real_recon(cls, base, state)

        def encode(text, encoding):
            seen.append(("encode", encoding))
            return real_encode(text, encoding)

        point = pickle.dumps(Point(1, 2), 1)
        data = pickle.dumps(b"\xffbytes", 2)
        self.assertEqual(pickle.loads(point), Point(1, 2))
        self.assertEqual(pickle.loads(data), b"\xffbytes")
        copyreg._reconstructor = recon
        _codecs.encode = encode
        try:
            self.assertEqual(pickle.loads(point), Point(1, 2))
            self.assertEqual(pickle.loads(data), b"\xffbytes")
        finally:
            copyreg._reconstructor = real_recon
            _codecs.encode = real_encode
        self.assertEqual(seen, [("recon", "Point"), ("encode", "latin1")])
        self.assertEqual(pickle.loads(point), Point(1, 2))
        self.assertEqual(pickle.loads(data), b"\xffbytes")
        self.assertEqual(len(seen), 2)

    def test_pickler_hooks_stay_in_charge(self):
        class Persistent(pickle.Pickler):
            def persistent_id(self, obj):
                return "point" if type(obj) is Point else None

        class Override(pickle.Pickler):
            def reducer_override(self, obj):
                if type(obj) is Point:
                    return (Empty, ())
                return NotImplemented

        class Back(pickle.Unpickler):
            def persistent_load(self, pid):
                return ("loaded", pid)

        for proto in OLD:
            f = io.BytesIO()
            Persistent(f, proto).dump([Point(1, 2), 3])
            f.seek(0)
            self.assertEqual(Back(f).load(), [("loaded", "point"), 3])
            f = io.BytesIO()
            Override(f, proto).dump([Point(1, 2), 3])
            self.assertEqual(pickle.loads(f.getvalue()), [Empty(), 3])
            f = io.BytesIO()
            p = pickle.Pickler(f, proto)
            p.dispatch_table = {Point: lambda obj: (Reduced, (obj.x,))}
            p.dump([Point(1, 2), 3])
            self.assertEqual(pickle.loads(f.getvalue()), [Reduced(1), 3])

    def test_copyreg_and_class_reducers(self):
        class Local:
            pass

        for proto in OLD:
            before = pickle.dumps(Point(5, 6), proto)
            copyreg.pickle(Point, lambda obj: (Reduced, (obj.y,)))
            try:
                self.assertEqual(pickle.loads(pickle.dumps(Point(5, 6), proto)),
                                 Reduced(6))
            finally:
                del copyreg.dispatch_table[Point]
            self.assertEqual(pickle.dumps(Point(5, 6), proto), before)
            Point.__reduce_ex__ = lambda self, proto: (Reduced, (self.x,))
            try:
                self.assertEqual(pickle.loads(pickle.dumps(Point(5, 6), proto)),
                                 Reduced(5))
            finally:
                del Point.__reduce_ex__
            self.assertEqual(pickle.dumps(Point(5, 6), proto), before)
            with self.assertRaises((pickle.PicklingError, AttributeError)):
                pickle.dumps(Local(), proto)
            if proto < 2:
                with self.assertRaises(TypeError):
                    pickle.dumps(Slotted(1, 2), proto)


if __name__ == "__main__":
    unittest.main()
