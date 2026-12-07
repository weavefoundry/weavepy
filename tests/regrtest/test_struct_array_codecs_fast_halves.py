"""The native halves of `struct`, `array`, `codecs.encode`/`decode` and
`bytearray` slice stores give what the Python paths give, in warm code:
every fixed-width code in each byte order, values at the edges of each
width, NaNs, errors, `Struct` methods against the module functions, array
construction from each initializer, and the codecs' notes on failure."""
import array
import codecs
import struct
import sys
import unittest

ROUNDS = 2000
ORDERS = "<>!=@"

# (code, values at the edges of its range, a value out of range)
INTS = [
    ("b", (-128, 0, 127), 128),
    ("B", (0, 1, 255), 256),
    ("h", (-32768, -1, 32767), 32768),
    ("H", (0, 0x1234, 65535), -1),
    ("i", (-2**31, 7, 2**31 - 1), 2**31),
    ("I", (0, 2**32 - 1), 2**32),
    ("l", (-2**31, 2**31 - 1), None),
    ("L", (0, 2**32 - 1), None),
    ("q", (-2**63, 0, 2**63 - 1), 2**63),
    ("Q", (0, 2**63 - 1, 2**63, 2**64 - 1), 2**64),
]


def warm(f, *args):
    """`f(*args)` over a warm loop; every answer must be equal."""
    first = f(*args)
    for _ in range(ROUNDS):
        again = f(*args)
        assert again == first, (again, first)
    return first


class StructCodes(unittest.TestCase):
    def test_integers_in_every_byte_order(self):
        for order in ORDERS:
            for code, values, _ in INTS:
                fmt = order + code
                s = struct.Struct(fmt)
                for v in values:
                    if order == "@" and code in "lL" and abs(v) >= 2**31:
                        continue
                    packed = warm(s.pack, v)
                    self.assertEqual(packed, struct.pack(fmt, v), fmt)
                    self.assertEqual(len(packed), s.size)
                    self.assertEqual(warm(s.unpack, packed), (v,), fmt)
                    self.assertEqual(warm(struct.unpack, fmt, packed), (v,))

    def test_known_bytes(self):
        self.assertEqual(struct.pack("<H", 0x1234), b"\x34\x12")
        self.assertEqual(struct.pack(">H", 0x1234), b"\x12\x34")
        self.assertEqual(struct.pack("!i", -2), b"\xff\xff\xff\xfe")
        self.assertEqual(struct.pack("<q", -1), b"\xff" * 8)
        self.assertEqual(struct.pack(">Q", 2**64 - 1), b"\xff" * 8)
        self.assertEqual(struct.pack("<d", 1.5), b"\x00" * 6 + b"\xf8\x3f")
        self.assertEqual(struct.pack(">d", -2.0), b"\xc0" + b"\x00" * 7)
        self.assertEqual(struct.unpack(">Q", b"\xff" * 8), (2**64 - 1,))
        self.assertEqual(struct.unpack("<f", b"\x00\x00\xc0\x3f"), (1.5,))

    def test_out_of_range_and_wrong_types(self):
        for order in "<>":
            for code, _, bad in INTS:
                if bad is None:
                    continue
                s = struct.Struct(order + code)
                for _ in range(50):
                    with self.assertRaises(struct.error):
                        s.pack(bad)
                    with self.assertRaises(struct.error):
                        s.pack("x")
        with self.assertRaises(struct.error):
            struct.pack("<d", "x")
        with self.assertRaises(struct.error):
            struct.pack("<H", 1.5)
        with self.assertRaises(struct.error):
            struct.pack("<HH", 1)

    def test_bools_and_index_values_pack_as_ints(self):
        class Idx:
            def __index__(self):
                return 7
        for fmt in ("<H", ">q", "<B"):
            self.assertEqual(warm(struct.pack, fmt, True), struct.pack(fmt, 1))
            self.assertEqual(warm(struct.pack, fmt, Idx()), struct.pack(fmt, 7))
        self.assertEqual(warm(struct.pack, "<d", 3), struct.pack("<d", 3.0))

    def test_floats_and_nans(self):
        nan = float("nan")
        for order in ORDERS:
            for code in "fd":
                fmt = order + code
                for v in (0.0, -0.0, 1.5, -2.25, float("inf"), -float("inf")):
                    packed = warm(struct.pack, fmt, v)
                    (back,) = struct.unpack(fmt, packed)
                    self.assertEqual(back, v)
                    self.assertEqual(str(back), str(v))
                packed = struct.pack(fmt, nan)
                (back,) = struct.unpack(fmt, packed)
                self.assertNotEqual(back, back)
                self.assertEqual(struct.pack(fmt, back), packed)
        self.assertEqual(struct.pack(">d", nan), b"\x7f\xf8" + b"\x00" * 6)
        a, b = struct.unpack("<dd", struct.pack("<dd", nan, nan))
        self.assertIsNot(a, b)

    def test_mixed_formats(self):
        fmt = "<IHHd"
        s = struct.Struct(fmt)
        for i in range(ROUNDS):
            packed = s.pack(i, 1, 2, 1.5)
            self.assertEqual(s.unpack(packed), (i, 1, 2, 1.5))
        self.assertEqual(struct.calcsize(fmt), 16)
        self.assertEqual(warm(struct.calcsize, "@bq"), struct.calcsize("@bq"))
        self.assertEqual(struct.calcsize("@bq"), 16)
        self.assertEqual(struct.pack("@bq", 1, 2)[1:8], b"\x00" * 7)
        self.assertEqual(struct.unpack("<3sHx?", b"abc\x01\x00\x00\x01"),
                         (b"abc", 1, True))

    def test_few_item_formats(self):
        # (Up to four items of plain codes read into the tuple directly;
        # native alignment, pads, other codes and longer formats don't.)
        cases = [
            ("<HH", (1, 65535)), (">HH", (1, 2)), ("=hq", (-1, 2**62)),
            ("!dI", (0.25, 9)), ("<bBhH", (-1, 255, -2, 3)),
            ("<2H", (4, 5)), ("<2Hd", (4, 5, 1.5)), ("<IHHdB", (1, 2, 3, 0.5, 4)),
            ("<4b", (1, -1, 2, -2)), ("<5b", (1, -1, 2, -2, 3)),
            ("@BI", (1, 7)), ("@bq", (-3, 4)), ("@HH", (1, 2)),
            ("<HxH", (1, 2)), ("<H?", (1, True)), ("<Hc", (1, b"z")),
            ("<fH", (1.5, 3)), ("<Qq", (2**64 - 1, -2**63)),
        ]
        for fmt, values in cases:
            s = struct.Struct(fmt)
            packed = s.pack(*values)
            self.assertEqual(warm(s.unpack, packed), values, fmt)
            self.assertEqual(warm(struct.unpack, fmt, packed), values, fmt)
            self.assertEqual(warm(s.unpack_from, b"\0" + packed, 1), values, fmt)

            def walk(s, data):
                return list(s.iter_unpack(data))
            self.assertEqual(warm(walk, s, packed * 3), [values] * 3, fmt)
        with self.assertRaises(struct.error):
            struct.Struct("<HH").unpack(b"\0\0\0")

    def test_calcsize_errors(self):
        with self.assertRaises(struct.error):
            struct.calcsize("<Z")
        with self.assertRaises(TypeError):
            struct.calcsize(3)
        self.assertEqual(struct.calcsize(b"<H"), 2)


class StructMethods(unittest.TestCase):
    def test_unpack_from_against_the_module(self):
        s = struct.Struct("<IHHd")
        data = s.pack(7, 1, 2, 1.5) * 3
        for buffer in (data, bytearray(data), memoryview(data)):
            for off in (0, 16, 32, -16):
                want = struct.unpack_from("<IHHd", buffer, off)
                self.assertEqual(warm(s.unpack_from, buffer, off), want)
            self.assertEqual(warm(s.unpack_from, buffer), (7, 1, 2, 1.5))
            self.assertEqual(s.unpack_from(buffer, offset=16), (7, 1, 2, 1.5))
            with self.assertRaises(struct.error):
                s.unpack_from(buffer, 40)

    def test_pack_into_against_the_module(self):
        s = struct.Struct(">HHq")
        for target in (bytearray(32),
                       memoryview(bytearray(32))):
            for _ in range(ROUNDS):
                self.assertIsNone(s.pack_into(target, 4, 1, 2, -3))
            want = bytearray(32)
            struct.pack_into(">HHq", want, 4, 1, 2, -3)
            self.assertEqual(bytes(target), bytes(want))
            with self.assertRaises(struct.error):
                s.pack_into(target, 30, 1, 2, 3)
            with self.assertRaises(struct.error):
                s.pack_into(target, 0, 1, 2)
        with self.assertRaises(TypeError):
            s.pack_into(b"x" * 32, 0, 1, 2, 3)
        with self.assertRaises(TypeError):
            s.pack_into(memoryview(b"x" * 32), 0, 1, 2, 3)

    def test_iter_unpack_against_the_module(self):
        s = struct.Struct("<Hh")
        data = bytes(range(40))
        want = list(struct.iter_unpack("<Hh", data))
        for _ in range(ROUNDS // 10):
            self.assertEqual(list(s.iter_unpack(data)), want)
        it = s.iter_unpack(bytearray(data))
        self.assertEqual(it.__length_hint__(), 10)
        self.assertEqual(list(it), want)
        with self.assertRaises(struct.error):
            s.iter_unpack(data[:-1])

    def test_a_subclass_and_a_half_built_struct(self):
        class Mine(struct.Struct):
            def unpack_from(self, buffer, offset=0):
                return ("mine",) + super().unpack_from(buffer, offset)
        m = Mine("<H")
        self.assertEqual(warm(m.unpack_from, b"\x01\x00"), ("mine", 1))
        self.assertEqual(warm(m.pack, 1), b"\x01\x00")
        half = struct.Struct.__new__(struct.Struct)
        for call in (lambda: half.unpack_from(b"ab"),
                     lambda: half.pack_into(bytearray(2), 0, 1),
                     lambda: half.iter_unpack(b"ab")):
            with self.assertRaises(RuntimeError):
                call()


class ArrayConstruction(unittest.TestCase):
    def test_from_bytes_and_bytearrays(self):
        raw = struct.pack("<4d", 1.0, 2.0, -3.5, 0.25)
        for source in (raw, bytearray(raw)):
            a = warm(array.array, "d", source)
            if sys.byteorder == "little":
                self.assertEqual(a.tolist(), [1.0, 2.0, -3.5, 0.25])
            self.assertEqual(a.tobytes(), raw)
            self.assertEqual(len(a), 4)
            a.append(9.0)
            self.assertEqual(len(a), 5)
            self.assertEqual(bytes(source), raw)
        self.assertEqual(warm(array.array, "B", b"\x01\x02").tolist(), [1, 2])
        with self.assertRaises(ValueError):
            array.array("d", b"\x00" * 7)
        with self.assertRaises(ValueError):
            array.array("H", bytearray(3))

    def test_from_an_array(self):
        a = array.array("i", range(-3, 5))
        b = warm(array.array, "i", a)
        self.assertEqual(b, a)
        self.assertIsNot(b, a)
        b[0] = 99
        self.assertEqual(a[0], -3)
        # (Another typecode converts each item.)
        self.assertEqual(warm(array.array, "q", a).tolist(), a.tolist())
        self.assertEqual(warm(array.array, "d", a).tolist(),
                         [float(x) for x in a])
        with self.assertRaises(TypeError):
            array.array("d", array.array("w", "ab"))
        with self.assertRaises(TypeError):
            array.array("w", array.array("d", [1.0]))

    def test_other_initializers(self):
        self.assertEqual(warm(array.array, "d", [1.5, 2.5]).tolist(), [1.5, 2.5])
        self.assertEqual(warm(array.array, "h", (1, -2)).tolist(), [1, -2])
        self.assertEqual(warm(array.array, "h", range(3)).tolist(), [0, 1, 2])
        self.assertEqual(array.array("w", "hé").tolist(), ["h", "é"])
        with self.assertRaises(TypeError):
            array.array("d", "abc")
        with self.assertRaises(OverflowError):
            array.array("b", [200])

    def test_a_subclass(self):
        class Arr(array.array):
            pass
        a = warm(Arr, "d", b"\x00" * 16)
        self.assertIs(type(a), Arr)
        self.assertEqual(len(a), 2)
        b = warm(Arr, "d", array.array("d", [1.0]))
        self.assertIs(type(b), Arr)
        self.assertEqual(b.tolist(), [1.0])


class CodecsShortcuts(unittest.TestCase):
    def test_text_codecs_match_the_methods(self):
        text, data = "héllo wörld", "héllo wörld".encode()
        for name in ("utf-8", "utf8", "UTF-8", "latin-1", "latin1",
                     "iso-8859-1"):
            self.assertEqual(warm(codecs.encode, text, name),
                             text.encode(name))
            self.assertEqual(warm(codecs.decode, text.encode(name), name),
                             text)
        self.assertEqual(warm(codecs.encode, "abc", "ascii"), b"abc")
        self.assertEqual(warm(codecs.decode, data, "utf-8"), text)
        self.assertEqual(codecs.encode("é", "ascii", "replace"), b"?")
        self.assertEqual(codecs.decode(b"\xff", "utf-8", "ignore"), "")
        self.assertEqual(codecs.encode("x"), b"x")
        self.assertEqual(codecs.decode(b"x"), "x")

    def test_errors_carry_the_codec_note(self):
        with self.assertRaises(UnicodeEncodeError) as cm:
            codecs.encode("é", "ascii")
        self.assertIn("encoding with 'ascii' codec failed",
                      cm.exception.__notes__)
        with self.assertRaises(UnicodeDecodeError) as cm:
            codecs.decode(b"\xff", "utf-8")
        self.assertIn("decoding with 'utf-8' codec failed",
                      cm.exception.__notes__)
        with self.assertRaises(LookupError):
            codecs.encode("x", "no-such-codec")

    def test_other_values_take_the_registry(self):
        self.assertEqual(codecs.encode(b"ab", "hex"), b"6162")
        self.assertEqual(codecs.decode("6162", "hex"), b"ab")
        self.assertEqual(codecs.decode(bytearray(b"ab"), "utf-8"), "ab")
        self.assertEqual(codecs.decode(memoryview(b"ab"), "latin-1"), "ab")
        self.assertEqual(codecs.encode("abc", "rot13"), "nop")

    def test_a_registered_search_function(self):
        calls = []

        def search(name):
            if name == "weavepy_test_upper":
                calls.append(name)
                return codecs.CodecInfo(
                    lambda s, errors="strict": (s.upper().encode(), len(s)),
                    lambda b, errors="strict": (bytes(b).decode().lower(), len(b)),
                    name=name)
            return None
        codecs.register(search)
        try:
            self.assertEqual(codecs.encode("ab", "weavepy_test_upper"), b"AB")
            self.assertEqual(codecs.encode("ab", "utf-8"), b"ab")
        finally:
            codecs.unregister(search)
        self.assertTrue(calls)


class BytearraySliceStores(unittest.TestCase):
    def test_a_memoryview_source(self):
        src = bytes(range(256)) * 2
        for _ in range(ROUNDS // 10):
            b = bytearray()
            b[:] = memoryview(src)
            self.assertEqual(b, src)
        b = bytearray(b"0123456789")
        b[2:5] = memoryview(b"ab")
        self.assertEqual(b, b"01ab56789")
        b[::2] = memoryview(b"xyzvw")
        self.assertEqual(b, b"x1ybz6v8w")
        with self.assertRaises(ValueError):
            b[::2] = memoryview(b"xy")

    def test_a_formatted_and_a_strided_view(self):
        b = bytearray(8)
        b[:] = memoryview(array.array("H", [1, 2]))
        self.assertEqual(bytes(b), array.array("H", [1, 2]).tobytes())
        b = bytearray(3)
        b[:] = memoryview(b"abcdef")[::2]
        self.assertEqual(b, b"ace")

    def test_a_released_view_and_an_exported_target(self):
        m = memoryview(b"abc")
        m.release()
        b = bytearray(b"xyz")
        with self.assertRaises(ValueError):
            b[:] = m
        self.assertEqual(b, b"xyz")
        held = memoryview(b)
        with self.assertRaises(BufferError):
            b[:] = memoryview(b"longer")
        held.release()
        b[:] = memoryview(b"longer")
        self.assertEqual(b, b"longer")

    def test_a_view_of_the_target_itself(self):
        b = bytearray(b"abcdef")
        b[1:4] = memoryview(b)[:3]
        self.assertEqual(b, b"aabcef")
        with self.assertRaises(BufferError):
            b[1:] = memoryview(b)[:3]


if __name__ == "__main__":
    unittest.main()
