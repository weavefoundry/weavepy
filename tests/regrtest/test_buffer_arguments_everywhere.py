"""Functions that take bytes take whatever exports a buffer.

An `array`, an `mmap`, a ctypes array, an object with `__buffer__`, and a
`bytearray` subclass must do wherever `bytes` does, by their bytes and not
by their items.
"""

import array
import base64
import binascii
import bz2
import codecs
import hashlib
import hmac
import io
import json
import lzma
import marshal
import mmap
import pickle
import re
import socket
import struct
import unittest
import zlib

try:
    import ctypes
except ImportError:
    ctypes = None


class Exports:
    def __init__(self, data):
        self.data = bytearray(data)

    def __buffer__(self, flags):
        return memoryview(self.data)


class Sub(bytearray):
    pass


def mapped(data):
    m = mmap.mmap(-1, len(data))
    m[:] = data
    return m


def exporters(data):
    out = [
        array.array("B", data),
        mapped(data),
        Exports(data),
        Sub(data),
        memoryview(bytearray(data)),
        bytearray(data),
    ]
    if len(data) % 4 == 0:
        out.append(array.array("i", data))
    if ctypes is not None:
        out.append((ctypes.c_char * len(data)).from_buffer_copy(data))
    return out


DATA = b"ABCDEFGHIJKLMNOP"
READERS = {
    "bytes": bytes,
    "bytearray": bytearray,
    "add": lambda b: b"<" + b,
    "iadd": lambda b: bytearray(b"<").__iadd__(b),
    "join": lambda b: b"-".join([b, b"x", b]),
    "from_bytes": lambda b: int.from_bytes(b, "big"),
    "crc32": zlib.crc32,
    "binascii.crc32": binascii.crc32,
    "adler32": zlib.adler32,
    "zlib": lambda b: zlib.decompress(zlib.compress(b)),
    "bz2": lambda b: bz2.decompress(bz2.compress(b)),
    "lzma": lambda b: lzma.decompress(lzma.compress(b)),
    "hexlify": binascii.hexlify,
    "b64encode": base64.b64encode,
    "b2a_base64": binascii.b2a_base64,
    "sha256": lambda b: hashlib.sha256(b).digest(),
    "hmac": lambda b: hmac.new(b"k", b, "sha1").digest(),
    "compare_digest": lambda b: (hmac.compare_digest(b, DATA), hmac.compare_digest(DATA[1:], b)),
    "BytesIO": lambda b: io.BytesIO(b).read(5),
    "BytesIO.write": lambda b: (lambda f: (f.write(b), f.getvalue()))(io.BytesIO()),
    "BufferedWriter": lambda b: (lambda f: (f.write(b), f.flush(), f.raw.getvalue()))(
        io.BufferedWriter(io.BytesIO())),
    "str": lambda b: str(b, "latin-1"),
    "codecs.decode": lambda b: codecs.decode(b, "utf-8"),
    "find": lambda b: (b"xx" + DATA).find(b),
    "count": lambda b: (DATA * 3).count(b),
    "in": lambda b: b in b"xx" + DATA,
    "split": lambda b: (b"1" + DATA + b"2").split(b),
    "partition": lambda b: (b"1" + DATA + b"2").partition(b)[::2],
    "replace": lambda b: b"abc".replace(b"b", b),
    "strip": lambda b: b"ABxyBA".strip(b),
    "startswith": lambda b: (DATA + b"q").startswith(b),
    "translate": lambda b: b"AxBy".translate(None, b),
    "slice store": lambda b: (lambda x: (x.__setitem__(slice(1, 2), b), x))(bytearray(b"123")),
    "eq": lambda b: memoryview(DATA) == memoryview(b).cast("B"),
    "unpack": lambda b: struct.unpack("<4I", b),
    "unpack_from": lambda b: struct.unpack_from("<I", b, 8),
    "iter_unpack": lambda b: list(struct.iter_unpack("<II", b)),
    "%b": lambda b: b"[%b]" % (b,),
    "re.search": lambda b: re.search(b"C.", b).group(),
    "re.span": lambda b: [m.span() for m in re.finditer(b"[B-D]|P$", b)],
    "re.sub": lambda b: re.sub(b"[^A-C]", b"", b),
}


class Readers(unittest.TestCase):
    def test_every_reader(self):
        for name, f in READERS.items():
            want = f(DATA)
            for b in exporters(DATA):
                with self.subTest(name=name, kind=type(b).__name__):
                    self.assertEqual(f(b), want)

    def test_serialized_data(self):
        value = {"a": [1, 2.5, None], "b": "text \u00e9"}
        for dumps, loads in (
                (lambda v: pickle.dumps(v, 5), pickle.loads),
                (marshal.dumps, marshal.loads)):
            data = dumps(value)
            data += b"\0" * (-len(data) % 4)
            for b in exporters(data):
                self.assertEqual(loads(b), value)
        for b in (bytearray(json.dumps(value).encode()), Sub(json.dumps(value).encode())):
            self.assertEqual(json.loads(b), value)

    def test_socket_calls(self):
        for b in exporters(DATA):
            x, y = socket.socketpair()
            with x, y:
                self.assertEqual(x.send(b), 16)
                self.assertEqual(y.recv(20), DATA)
                x.sendall(b)
                self.assertEqual(y.recv(20), DATA)
        want = socket.inet_ntop(socket.AF_INET, b"\x7f\0\0\1")
        for b in exporters(b"\x7f\0\0\1"):
            self.assertEqual(socket.inet_ntop(socket.AF_INET, b), want)

    def test_wide_items_count_by_bytes(self):
        a = array.array("i", [0x41414141, 0x42424242])
        self.assertEqual(re.fullmatch(b"A{4}B{4}", a).span(), (0, 8))
        self.assertEqual(re.compile(b"B+").search(a, 5).group(), b"BBB")
        self.assertEqual(bytes(b"x" + a), b"xAAAABBBB")


class Writers(unittest.TestCase):
    def test_into(self):
        for b in exporters(bytes(16)):
            with self.subTest(kind=type(b).__name__):
                self.assertEqual(io.BytesIO(DATA).readinto(b), 16)
                self.assertEqual(bytes(memoryview(b).cast("B")), DATA)
                self.assertEqual(io.BufferedReader(io.BytesIO(b"xyz")).readinto(b), 3)
                self.assertEqual(bytes(memoryview(b).cast("B"))[:4], b"xyzD")
                struct.pack_into("<I", b, 4, 0x31323334)
                self.assertEqual(bytes(memoryview(b).cast("B"))[3:9], b"D4321I")
                x, y = socket.socketpair()
                with x, y:
                    x.sendall(b"12")
                    self.assertEqual(y.recv_into(b), 2)
                self.assertEqual(bytes(memoryview(b).cast("B"))[:3], b"12z")

    def test_read_only(self):
        for b in (DATA, memoryview(DATA)):
            with self.assertRaises(TypeError):
                io.BytesIO(b"x").readinto(b)
            with self.assertRaises(TypeError):
                struct.pack_into("<I", b, 0, 1)

    def test_what_exports_nothing(self):
        for bad in ("text", 5, None, [1, 2], object()):
            for f in (zlib.crc32, binascii.hexlify, base64.b64encode,
                      lambda b: b"a" + b, lambda b: b"-".join([b]),
                      lambda b: hashlib.md5(b), lambda b: struct.unpack("B", b)):
                with self.assertRaises(TypeError):
                    f(bad)


if __name__ == "__main__":
    unittest.main()
