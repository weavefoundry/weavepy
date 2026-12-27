"""ctypes: structures, arrays, and pointers read and stored in every shape,
C functions called with every sort of argument, and callbacks from C."""

import ctypes as C
import gc
import os
import sys
import threading
import unittest
import weakref

if os.name == "nt":
    libc = C.cdll.msvcrt
else:
    libc = C.CDLL(None)

INTS = [C.c_byte, C.c_ubyte, C.c_short, C.c_ushort, C.c_int, C.c_uint,
        C.c_long, C.c_ulong, C.c_longlong, C.c_ulonglong]


class Point(C.Structure):
    _fields_ = [("x", C.c_int), ("y", C.c_double)]


class Mixed(C.Structure):
    _fields_ = [
        ("name", C.c_char * 4), ("p", Point), ("next", C.POINTER(Point)),
        ("low", C.c_uint, 3), ("signed", C.c_int, 5), ("arr", C.c_short * 3),
        ("s", C.c_char_p), ("flag", C.c_bool), ("one", C.c_char),
    ]


class Big(C.BigEndianStructure):
    _fields_ = [("a", C.c_uint16), ("b", C.c_int32), ("d", C.c_double)]


class Either(C.Union):
    _fields_ = [("i", C.c_uint32), ("b", C.c_ubyte * 4)]


class DataTest(unittest.TestCase):
    def test_integers_wrap(self):
        for t in INTS:
            bits = C.sizeof(t) * 8
            for v in (0, 1, -1, 127, 128, 255, 256, 1 << 31, 1 << 63,
                      -(1 << 63), (1 << 64) - 1, 1 << 70, -(1 << 70) - 3):
                want = v & ((1 << bits) - 1)
                if t(-1).value < 0 and want >> (bits - 1):
                    want -= 1 << bits
                for _ in range(3):
                    self.assertEqual(t(v).value, want)
                    self.assertEqual((t * 2)(v, 0)[0], want)
        with self.assertRaises(TypeError):
            C.c_int(1.5)
        with self.assertRaises(TypeError):
            C.c_int("1")

    def test_floats(self):
        for _ in range(3):
            self.assertEqual(C.c_double(1.5).value, 1.5)
            self.assertEqual(C.c_double(3).value, 3.0)
            self.assertEqual(C.c_float(0.1).value, 0.10000000149011612)
            self.assertEqual(C.c_float(1e300).value, float("inf"))
            self.assertEqual(C.c_float(-1e300).value, float("-inf"))
            nan = C.c_double(float("nan")).value
            self.assertNotEqual(nan, nan)

    def test_fields(self):
        for i in range(5):
            m = Mixed(b"ab", (1, 2.5))
            self.assertEqual((m.name, m.p.x, m.p.y), (b"ab", 1, 2.5))
            m.name = b"wxyz"
            self.assertEqual(m.name, b"wxyz")
            m.name = b"q"
            self.assertEqual(m.name, b"q")
            self.assertEqual(bytes(m)[:4], b"q\0yz")
            m.low, m.signed = i + 6, i - 20
            self.assertEqual((m.low, m.signed),
                             ((i + 6) & 7, (i - 20 + 16) % 32 - 16))
            m.p.x = i
            self.assertEqual(m.p.x, i)
            m.p = Point(7, 8)
            self.assertEqual((m.p.x, m.p.y), (7, 8.0))
            m.arr[1] = -i
            self.assertEqual(list(m.arr), [0, -i, 0])
            m.arr = (4, 5)
            self.assertEqual(list(m.arr), [4, 5, 0])
            m.s = b"text %d" % i
            self.assertEqual(m.s, b"text %d" % i)
            m.s = None
            self.assertIsNone(m.s)
            m.flag, m.one = 5, b"z"
            self.assertIs(m.flag, True)
            self.assertEqual(m.one, b"z")
            self.assertFalse(m.next)
            m.next = C.pointer(m.p)
            m.next.contents.x = 99
            self.assertEqual(m.p.x, 99)
            m.next = None
            with self.assertRaises(ValueError):
                m.next.contents
            with self.assertRaises(TypeError):
                m.p = 5
            with self.assertRaises(ValueError):
                m.name = b"too long"

    def test_making_structures(self):
        for _ in range(3):
            p = Point(3, y=4.5)
            self.assertEqual((p.x, p.y), (3, 4.5))
            p = Point(y=1)
            self.assertEqual((p.x, p.y), (0, 1.0))
            with self.assertRaisesRegex(TypeError, "duplicate values"):
                Point(1, x=2)
            with self.assertRaisesRegex(TypeError, "too many init"):
                Point(1, 2, 3)
            self.assertEqual(Point(z=5).z, 5)

        class Sub(Point):
            _fields_ = [("z", C.c_byte)]

        class Noted(Point):
            seen = []

            def __setattr__(self, name, value):
                self.seen.append(name)
                super().__setattr__(name, value)

        for _ in range(3):
            s = Sub(1, 2, 3)
            self.assertEqual((s.x, s.y, s.z), (1, 2.0, 3))
        Noted(1, y=2)
        self.assertEqual(Noted.seen, ["x", "y"])

    def test_a_property_over_a_field(self):
        class Shadowed(Point):
            x = property(lambda self: "mine", lambda self, v: None)

        for _ in range(3):
            self.assertEqual(Shadowed(5, 6.0).x, "mine")

    def test_byte_order(self):
        for _ in range(3):
            b = Big(0x1234, -2, 1.5)
            self.assertEqual((b.a, b.b, b.d), (0x1234, -2, 1.5))
            self.assertEqual(bytes(b)[:2], b"\x12\x34")
            e = Either(i=0x01020304)
            want = [4, 3, 2, 1] if sys.byteorder == "little" else [1, 2, 3, 4]
            self.assertEqual(list(e.b), want)
            e.b[0] = 0xff
            self.assertNotEqual(e.i, 0x01020304)

    def test_arrays(self):
        A = C.c_int * 5
        for _ in range(3):
            a = A(1, 2, 3)
            self.assertEqual(list(a), [1, 2, 3, 0, 0])
            self.assertEqual((a[-1], a[True], len(a)), (0, 2, 5))
            a[-1] = 9
            self.assertEqual(a[1:], [2, 3, 0, 9])
            self.assertEqual(a[::-2], [9, 3, 1])
            a[1:3] = [7, 8]
            a[3:] = (5, 6)
            self.assertEqual(a[:], [1, 7, 8, 5, 6])
            for bad in (5, -6):
                with self.assertRaises(IndexError):
                    a[bad]
                with self.assertRaises(IndexError):
                    a[bad] = 1
            with self.assertRaises(TypeError):
                a["x"]
            with self.assertRaises(TypeError):
                a[0] = "x"
            with self.assertRaises(TypeError):
                a[0] = C.c_short(3)
            with self.assertRaises(ValueError):
                a[0:2] = [1]
            with self.assertRaises(IndexError):
                A(1, 2, 3, 4, 5, 6)
        points = (Point * 3)((1, 2), Point(3, 4))
        points[2] = 5, 6
        self.assertEqual([p.x for p in points], [1, 3, 5])
        grid = (C.c_byte * 2 * 2)((1, 2), (3, 4))
        self.assertEqual([list(row) for row in grid], [[1, 2], [3, 4]])

    def test_text_buffers(self):
        for _ in range(3):
            b = C.create_string_buffer(b"abc", 6)
            self.assertEqual((b.value, b.raw), (b"abc", b"abc\0\0\0"))
            b.value = b"hi"
            self.assertEqual(b.raw, b"hi\0\0\0\0")
            b.raw = b"xy"
            self.assertEqual(b[:4], b"xy\0\0")
            b[3] = b"!"
            self.assertEqual(b[3], b"!")
            self.assertEqual(len(b), 6)
            with self.assertRaises(ValueError):
                b.value = b"seven c"
            with self.assertRaises(ValueError):
                b.raw = b"seven c"
            b.value = b"sixsix"
            self.assertEqual(b.value, b"sixsix")
        w = C.create_unicode_buffer("h\u00e9", 4)
        self.assertEqual((w.value, w[1]), ("h\u00e9", "\u00e9"))

    def test_buffers(self):
        for _ in range(3):
            p = Point.from_buffer_copy(bytes(Point(5, 1.0)))
            self.assertEqual((p.x, p.y), (5, 1.0))
            with self.assertRaises(ValueError):
                Point.from_buffer_copy(b"short")
            with self.assertRaises(ValueError):
                Point.from_buffer_copy(bytes(99), -1)
            data = bytearray(8)
            n = C.c_uint16.from_buffer(data, 2)
            n.value = 0x0101
            self.assertEqual(data, b"\0\0\x01\x01\0\0\0\0")
            v = C.c_uint16.from_address(C.addressof(n))
            v.value += 1
            self.assertEqual(n.value, 0x0102)

    def test_pointers(self):
        IP = C.POINTER(C.c_int)
        for _ in range(3):
            n = C.c_int(5)
            p = C.pointer(n)
            p[0] += 1
            p.contents.value += 1
            self.assertEqual((n.value, p[0], bool(p)), (7, 7, True))
            a = (C.c_int * 3)(1, 2, 3)
            q = IP(a)
            self.assertEqual((q[0], q[2], q[0:3]), (1, 3, [1, 2, 3]))
            q[1] = 50
            self.assertEqual(a[1], 50)
            q.contents = n
            self.assertEqual(q[0], 7)
            null = IP()
            self.assertFalse(null)
            for bad in (lambda: null.contents, lambda: null[0]):
                with self.assertRaises(ValueError):
                    bad()
            with self.assertRaises(TypeError):
                IP(5)
            ps = C.pointer(Point(1, 2))
            self.assertEqual((ps[0].x, ps.contents.y), (1, 2.0))
            self.assertEqual(C.cast(ps, C.c_void_p).value,
                             C.addressof(ps.contents))
            self.assertEqual(C.cast(a, IP)[1], 50)

    def test_what_is_kept_alive(self):
        class Held(Point):
            pass

        for _ in range(3):
            h = Held(1, 2)
            gone = weakref.ref(h)
            p = C.pointer(h)
            del h
            gc.collect()
            self.assertEqual(p.contents.x, 1)
            self.assertIsNotNone(gone())
            inner = p.contents
            del p
            gc.collect()
            self.assertEqual(inner.x, 1)
            del inner
            gc.collect()
            self.assertIsNone(gone())

        class Node(C.Structure):
            _fields_ = [("s", C.c_char_p), ("t", C.c_char_p * 2)]

        n = Node(b"one", (b"two", b"three"))
        self.assertEqual(n._objects, {"0": b"one", "1": {"0": b"two",
                                                         "1": b"three"}})
        n.t[1] = b"four"
        self.assertEqual(n._objects["1:1"], b"four")
        self.assertEqual((n.s, n.t[0], n.t[1]), (b"one", b"two", b"four"))

    def test_subclasses(self):
        class Num(C.c_int):
            def double(self):
                return self.value * 2

        class S(C.Structure):
            _fields_ = [("n", Num)]

        for _ in range(3):
            s = S(4)
            self.assertIs(type(s.n), Num)
            self.assertEqual(s.n.double(), 8)
            a = (Num * 2)(5, 6)
            self.assertEqual(a[1].double(), 12)

        class Odd(C.c_int):
            value = "own"

        self.assertEqual(Odd(3).value, "own")
        self.assertEqual(C.c_int(value=3).value, 0)

    def test_sizes(self):
        self.assertEqual(C.sizeof(Point), 16)
        self.assertEqual(C.sizeof(Point()), 16)
        self.assertEqual(C.alignment(Point), C.alignment(C.c_double))
        b = C.create_string_buffer(3)
        C.resize(b, 10)
        self.assertEqual((C.sizeof(b), C.sizeof(type(b))), (10, 3))
        for bad in (C.sizeof, C.alignment, C.addressof, C.byref):
            with self.assertRaises(TypeError):
                bad(5)

    def test_what_the_functions_are(self):
        for f in (C.byref, C.sizeof, C.alignment, C.addressof):
            self.assertEqual(type(f), type(len))
        self.assertIn("Point", repr(Point(1, 2)))
        self.assertFalse(hasattr(C.Array, "__iter__"))


class CallTest(unittest.TestCase):
    def test_abs(self):
        f = libc.abs
        for v in (-5, C.c_int(-5), C.c_short(-5), True):
            for _ in range(3):
                self.assertEqual(f(v), abs(getattr(v, "value", v)))
        for bad in (1.5, 1 << 70, object(), [1]):
            with self.assertRaises(C.ArgumentError):
                f(bad)
        f.argtypes = [C.c_int]
        for v in (-6, C.c_int(-6)):
            for _ in range(3):
                self.assertEqual(f(v), 6)
        with self.assertRaises(C.ArgumentError):
            f("x")
        with self.assertRaises(C.ArgumentError):
            f(C.c_double(1))
        with self.assertRaises(TypeError):
            f()

    def test_changing_a_function(self):
        f = libc.abs
        self.assertEqual(f(-3), 3)
        f.restype = C.c_char
        self.assertEqual(f(-65), b"A")
        f.restype = None
        self.assertIsNone(f(-3))
        f.restype = lambda n: n + 100
        self.assertEqual(f(-3), 103)
        f.restype = C.c_int
        f.errcheck = lambda result, func, args: (result, args)
        self.assertEqual(f(-3), (3, (-3,)))
        del f.errcheck
        self.assertEqual(f(-3), 3)
        f.argtypes = [C.c_int]
        self.assertEqual(f(-4), 4)
        f.argtypes = None
        self.assertEqual(f(-4), 4)

    def test_strings(self):
        f = libc.strlen
        f.restype = C.c_size_t
        for arg in (b"hello", C.c_char_p(b"hello"),
                    C.create_string_buffer(b"hello"),
                    C.byref(C.create_string_buffer(b"hello"))):
            for _ in range(3):
                self.assertEqual(f(arg), 5)
        f.argtypes = [C.c_char_p]
        for arg in (b"hello", b"", C.c_char_p(b"four"),
                    C.create_string_buffer(b"buffer")):
            for _ in range(3):
                self.assertEqual(
                    f(arg), len(getattr(arg, "value", arg)))
        with self.assertRaises(C.ArgumentError):
            f("text")
        g = libc.strchr
        g.restype = C.c_char_p
        g.argtypes = [C.c_char_p, C.c_int]
        text = b"key=value"
        self.assertEqual(g(text, ord("=")), b"=value")
        self.assertIsNone(g(text, ord("!")))
        g.restype = C.POINTER(C.c_char)
        self.assertEqual(g(text, ord("v"))[0:5], b"value")
        self.assertFalse(g(text, ord("!")))

    def test_bytes_passed_stay_as_they_are(self):
        # A `char *` is into the object itself: the same for each call.
        f = libc.strchr
        f.restype = C.c_void_p
        for i in range(20):
            text = b"x" * i + b"!"
            self.assertEqual(f(text, ord("x") if i else ord("!")),
                             f(text, ord("x") if i else ord("!")))

    def test_memory_functions(self):
        for _ in range(3):
            a = C.create_string_buffer(b"abcdef")
            b = (C.c_char * 4)()
            C.memmove(b, a, 3)
            self.assertEqual(b.raw, b"abc\0")
            C.memmove(C.addressof(b) + 1, b"XY", 2)
            self.assertEqual(b.raw, b"aXY\0")
            C.memset(b, ord("z"), 2)
            self.assertEqual(b.raw, b"zzY\0")
            self.assertEqual(C.string_at(b), b"zzY")
            self.assertEqual(C.string_at(b, 4), b"zzY\0")
            self.assertEqual(C.string_at(C.addressof(a) + 2, 2), b"cd")
        with self.assertRaises(C.ArgumentError):
            C.memmove(Point(), a, 1)
        with self.assertRaises(C.ArgumentError):
            C.string_at(1.5)

    def test_floats(self):
        f = C.CFUNCTYPE(C.c_double, C.c_double, C.c_float, C.c_int)(
            lambda a, b, n: a * b + n)
        for _ in range(3):
            self.assertEqual(f(1.5, 2.0, 1), 4.0)
            self.assertEqual(f(3, 2, -1), 5.0)

    def test_many_arguments(self):
        T = C.CFUNCTYPE(C.c_longlong, *[C.c_longlong] * 7, *[C.c_double] * 9)
        f = T(lambda *a: sum(int(x) * (i + 1) for i, x in enumerate(a)))
        args = list(range(1, 17))
        for _ in range(3):
            self.assertEqual(f(*args),
                             sum(x * (i + 1) for i, x in enumerate(args)))


class CallbackTest(unittest.TestCase):
    def test_sorting(self):
        T = C.CFUNCTYPE(C.c_int, C.POINTER(C.c_int), C.POINTER(C.c_int))
        libc.qsort.argtypes = [C.c_void_p, C.c_size_t, C.c_size_t, T]
        libc.qsort.restype = None
        for _ in range(3):
            a = (C.c_int * 60)(*[(i * 37) % 61 for i in range(60)])
            want = sorted(a)
            libc.qsort(a, len(a), C.sizeof(C.c_int),
                       T(lambda x, y: x[0] - y[0]))
            self.assertEqual(list(a), want)

    def test_simple_values(self):
        for t, v in [(C.c_byte, -3), (C.c_ubyte, 200), (C.c_short, -300),
                     (C.c_longlong, -(1 << 40)), (C.c_ulonglong, 1 << 63),
                     (C.c_double, 2.5), (C.c_float, 0.5), (C.c_bool, True),
                     (C.c_char, b"q"), (C.c_void_p, 4096)]:
            seen = []
            f = C.CFUNCTYPE(t, t)(lambda x: seen.append(x) or x)
            for _ in range(3):
                self.assertEqual(f(v), v)
            self.assertEqual(seen, [v] * 3)
            self.assertIs(type(seen[0]), type(v))

    def test_a_callback_that_raises(self):
        caught = []
        hook, sys.unraisablehook = sys.unraisablehook, caught.append
        try:
            f = C.CFUNCTYPE(C.c_int, C.c_int)(lambda n: 1 // n)
            # (What C gets then is undefined.)
            self.assertEqual([f(1), f(0) and 0, f(1)], [1, 0, 1])
            g = C.CFUNCTYPE(C.c_int)(lambda: "text")
            g()
        finally:
            sys.unraisablehook = hook
        self.assertEqual([u.exc_type for u in caught],
                         [ZeroDivisionError, TypeError])
        self.assertIn("calling ctypes callback", caught[0].err_msg)
        self.assertIn("converting result", caught[1].err_msg)

    def test_it_lets_go_of_the_function(self):
        def cb():
            return 5

        gone = weakref.ref(cb)
        f = C.CFUNCTYPE(C.c_int)(cb)
        self.assertEqual(f(), 5)
        del cb, f
        gc.collect()
        self.assertIsNone(gone())


@unittest.skipIf(os.name == "nt", "uses the C library's threads")
class ThreadTest(unittest.TestCase):
    def test_a_call_that_waits_lets_others_run(self):
        # (It would never return otherwise.)
        r, w = os.pipe()
        try:
            started = threading.Event()
            done = []

            def reader():
                b = C.create_string_buffer(8)
                started.set()
                done.append((libc.read(r, b, C.c_size_t(8)), b.value))

            t = threading.Thread(target=reader, daemon=True)
            t.start()
            started.wait(30)
            os.write(w, b"hello")
            t.join(30)
            self.assertFalse(t.is_alive())
            self.assertEqual(done, [(5, b"hello")])
        finally:
            os.close(r)
            os.close(w)

    def test_callbacks_in_threads(self):
        T = C.CFUNCTYPE(C.c_int, C.c_int)
        f = T(lambda n: n + 1)
        out = []

        def work():
            total = 0
            for i in range(300):
                total += f(i)
            out.append(total)

        threads = [threading.Thread(target=work) for _ in range(4)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(out, [sum(range(1, 301))] * 4)

    def test_a_thread_that_c_started(self):
        T = C.CFUNCTYPE(C.c_void_p, C.c_void_p)
        seen = []
        local = threading.local()

        def body(arg):
            local.seen = arg
            seen.append((arg, local.seen, threading.get_ident()))
            return 7

        cb = T(body)
        create, join = libc.pthread_create, libc.pthread_join
        create.argtypes = [C.POINTER(C.c_void_p), C.c_void_p, T, C.c_void_p]
        join.argtypes = [C.c_void_p, C.POINTER(C.c_void_p)]
        for i in range(1, 6):
            t, r = C.c_void_p(), C.c_void_p()
            self.assertEqual(create(C.byref(t), None, cb, i), 0)
            self.assertEqual(join(t, C.byref(r)), 0)
            self.assertEqual(r.value, 7)
        self.assertEqual([s[:2] for s in seen], [(i, i) for i in range(1, 6)])
        self.assertNotIn(threading.get_ident(), {s[2] for s in seen})



class Stores(unittest.TestCase):
    def test_through_a_pointer(self):
        n = C.c_ushort(1)
        p = C.pointer(n)
        p[0] = C.c_ushort(2)
        self.assertEqual(n.value, 2)
        p[0] = 3
        self.assertEqual(n.value, 3)
        for wrong in (C.c_short(4), (C.c_ushort * 1)()):
            with self.assertRaisesRegex(TypeError, "incompatible types"):
                p[0] = wrong
        self.assertEqual(n.value, 3)

    def test_structures_through_a_pointer(self):
        class P(C.Structure):
            _fields_ = [("a", C.c_int), ("s", C.c_char_p)]

        items = (P * 2)()
        p = C.cast(items, C.POINTER(P))
        p[1] = P(5, b"kept")
        p[0] = (6, b"too")
        self.assertEqual([(i.a, i.s) for i in items],
                         [(6, b"too"), (5, b"kept")])
        for wrong, message in (
                (C.c_int(1), "incompatible types, %s instance" % C.c_int.__name__),
                (1.5, "expected P instance, got float"),
                (None, "expected P instance, got NoneType")):
            with self.assertRaisesRegex(TypeError, message):
                p[0] = wrong
        with self.assertRaises(RuntimeError):
            p[0] = (1, b"", 2)
        self.assertEqual(items[0].a, 6)

    def test_into_bits(self):
        class B(C.Structure):
            _fields_ = [("a", C.c_uint, 3), ("b", C.c_uint, 5)]

        b = B(7, 1)
        with self.assertRaisesRegex(TypeError, "incompatible types"):
            b.b = C.c_short(1)
        with self.assertRaises(TypeError):
            b.b = 1.5
        b.b = 33
        self.assertEqual((b.a, b.b), (7, 1))

    def test_names_in_errors(self):
        class Odd:
            pass

        with self.assertRaisesRegex(TypeError, r"not .*\.Odd$"):
            C.c_char(Odd())
        with self.assertRaisesRegex(TypeError, r"instance of .*\.Odd$"):
            C.c_wchar(Odd())

    def test_first_wrong_item_is_the_error(self):
        with self.assertRaises(TypeError):
            (C.c_int * 2)(1, b"", 3)
        with self.assertRaises(IndexError):
            (C.c_int * 2)(1, 2, 3)

    def test_runs_of_an_array(self):
        ends = (None, 0, 1, 2, -1, 9)
        for start in ends:
            for stop in ends:
                for step in (None, 1, 2, -1, -2):
                    for new in ([], [7], [7, 8], [7, 8, 9]):
                        run = slice(start, stop, step)
                        a = (C.c_int * 3)(1, 2, 3)
                        want = [1, 2, 3]
                        if len(want[run]) == len(new):
                            for i, v in zip(range(3)[run], new):
                                want[i] = v
                            a[run] = new
                        else:
                            with self.assertRaises(ValueError):
                                a[run] = new
                        self.assertEqual(list(a), want)
                        self.assertEqual(a[run], want[run])

    def test_module_of_an_array_type(self):
        self.assertEqual((C.c_int * 1717).__module__, __name__)
        self.assertEqual((1718 * C.c_int).__module__, __name__)
        self.assertIs(C.c_int * 1717, C.c_int * 1717)

    def test_bytes_of(self):
        class P(C.Structure):
            _fields_ = [("a", C.c_ubyte), ("b", C.c_ubyte * 2)]

        p = P(1, (2, 3))
        self.assertEqual(bytes(p), b"\1\2\3")
        self.assertEqual(bytes(p.b), b"\2\3")
        self.assertEqual(bytes((P * 2)(p, (4, (5, 6)))), b"\1\2\3\4\5\6")

        class Q(P):
            def __bytes__(self):
                return b"own"

        self.assertEqual(bytes(Q()), b"own")

    def test_walks(self):
        a = (C.c_int * 5)(*range(5))
        self.assertEqual([x for x in a], list(range(5)))
        self.assertEqual(tuple(a), tuple(range(5)))
        self.assertEqual(sorted(a, reverse=True), [4, 3, 2, 1, 0])
        self.assertEqual((sum(a), max(a), 3 in a, 9 in a), (10, 4, True, False))
        it = iter(a)
        next(it)
        a[1] = 77
        self.assertEqual(next(it), 77)

        class Twice(C.c_int * 3):
            def __getitem__(self, i):
                return 2 * super().__getitem__(i)

        self.assertEqual(list(Twice(1, 2, 3)), [2, 4, 6])

        class Last(C.c_int * 3):
            def __iter__(self):
                return iter([self[-1]])

        self.assertEqual(list(Last(1, 2, 3)), [3])
        with self.assertRaises(IndexError):
            a[5]
        with self.assertRaises(IndexError):
            a[-6] = 1
        with self.assertRaises(TypeError):
            a["x"]


if __name__ == "__main__":
    unittest.main()
