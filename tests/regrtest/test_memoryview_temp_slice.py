"""memoryview(data)[a:b] of a view no name holds: the sub-view is built in
place and the temporary view released. The exporter's export count, the
release hooks and the errors must be the general path's, warm and cold."""

import array
import gc
import unittest
import weakref

N = 300


class TestBytes(unittest.TestCase):
    def test_tail(self):
        data = b"hello world"
        def f(n):
            return memoryview(data)[n:]
        for i in range(N):
            n = i % 12
            v = f(n)
            self.assertIs(type(v), memoryview)
            self.assertEqual(bytes(v), data[n:])
            self.assertEqual(len(v), len(data[n:]))
            self.assertTrue(v.readonly)

    def test_head_and_middle(self):
        data = bytes(range(50))
        def head(n):
            return memoryview(data)[:n]
        def mid(a, b):
            return memoryview(data)[a:b]
        for i in range(N):
            self.assertEqual(head(i % 60).tobytes(), data[:i % 60])
            a, b = i % 17, (i * 7) % 55
            self.assertEqual(mid(a, b).tobytes(), data[a:b])
            self.assertEqual(mid(-a, b).tobytes(), data[-a:b])
            self.assertEqual(mid(a, -b).tobytes(), data[a:-b])

    def test_truth(self):
        data = b"abc"
        def rest(n):
            v = memoryview(data)[n:]
            if not v:
                return None
            return v
        for i in range(N):
            n = i % 5
            r = rest(n)
            if n >= 3:
                self.assertIsNone(r)
            else:
                self.assertEqual(bytes(r), data[n:])

    def test_obj_is_the_exporter(self):
        data = b"hello"
        def f():
            return memoryview(data)[1:]
        for _ in range(N):
            self.assertIs(f().obj, data)

    def test_sub_view_of_sub_view(self):
        data = b"0123456789"
        def f():
            return memoryview(data)[2:][3:]
        for _ in range(N):
            self.assertEqual(bytes(f()), b"56789")

    def test_empty(self):
        def f():
            return memoryview(b"")[0:]
        for _ in range(N):
            self.assertEqual(len(f()), 0)

    def test_send_loop_shape(self):
        # asyncio's transport: data = memoryview(data)[n:]; if not data: ...
        sent = []
        def send(data):
            sent.append(bytes(data[:3]))
            return min(3, len(data))
        def write(data):
            while True:
                n = send(data)
                data = memoryview(data)[n:]
                if not data:
                    return
        for _ in range(N):
            sent.clear()
            write(b"abcdefgh")
            self.assertEqual(sent, [b"abc", b"def", b"gh"])


class TestBytearray(unittest.TestCase):
    def test_export_count(self):
        ba = bytearray(b"hello world")
        def f(n):
            return memoryview(ba)[n:]
        for i in range(N):
            v = f(i % 5)
            self.assertFalse(v.readonly)
            with self.assertRaises(BufferError):
                ba.append(1)
            v.release()
            ba.append(1)
            ba.pop()
        self.assertEqual(ba, b"hello world")

    def test_dropped_sub_view_frees_the_export(self):
        ba = bytearray(b"hello world")
        def f(n):
            return len(memoryview(ba)[n:])
        for i in range(N):
            self.assertEqual(f(i % 5), 11 - i % 5)
            ba.extend(b"x")
            del ba[-1:]
        self.assertEqual(ba, b"hello world")

    def test_writes_reach_the_buffer(self):
        ba = bytearray(10)
        def f(i):
            v = memoryview(ba)[i:]
            v[0] = 7
        for i in range(N):
            f(i % 10)
        self.assertEqual(ba, bytes([7] * 10))

    def test_context_manager(self):
        ba = bytearray(b"abcdef")
        def f():
            with memoryview(ba)[2:] as v:
                return bytes(v)
        for _ in range(N):
            self.assertEqual(f(), b"cdef")
            ba += b"!"
            del ba[-1:]


class TestOtherExporters(unittest.TestCase):
    def test_array(self):
        a = array.array("i", range(10))
        def f(n):
            return memoryview(a)[n:]
        for i in range(N):
            n = i % 10
            v = f(n)
            self.assertEqual(v.tolist(), list(range(n, 10)))
            self.assertEqual(v.itemsize, a.itemsize)
            with self.assertRaises(BufferError):
                a.append(1)
            del v
            gc.collect() if i % 50 == 0 else None
            a.append(1)
            a.pop()

    def test_view_of_view(self):
        data = b"hello world"
        base = memoryview(data)
        def f(n):
            return memoryview(base)[n:]
        for i in range(N):
            self.assertEqual(bytes(f(i % 4)), data[i % 4:])
        base.release()
        with self.assertRaises(ValueError):
            f(1)

    def test_cast_view(self):
        data = bytes(range(16))
        def f():
            return memoryview(data).cast("H")[1:]
        for _ in range(N):
            v = f()
            self.assertEqual(v.itemsize, 2)
            self.assertEqual(len(v), 7)

    def test_buffer_protocol_class(self):
        log = []
        class B:
            def __init__(self):
                self.data = bytearray(b"0123456789")
            def __buffer__(self, flags):
                log.append("get")
                return memoryview(self.data)
            def __release_buffer__(self, view):
                log.append("release")
                view.release()
        b = B()
        def f(n):
            return memoryview(b)[n:]
        for i in range(N):
            log.clear()
            v = f(i % 4)
            self.assertEqual(bytes(v), b.data[i % 4:])
            self.assertEqual(log[0], "get")
            v.release()
            del v
            gc.collect() if i % 60 == 0 else None
        # Every export was given back: the bytearray can change size.
        gc.collect()
        b.data.append(1)


class TestHooks(unittest.TestCase):
    def test_named_view_is_kept(self):
        data = b"hello"
        def f():
            m = memoryview(data)
            s = m[1:]
            return m, s
        for _ in range(N):
            m, s = f()
            self.assertEqual(bytes(m), data)
            self.assertEqual(bytes(s), data[1:])
            m.release()
            self.assertEqual(bytes(s), data[1:])

    def test_weakref_to_sub_view(self):
        data = b"hello"
        dead = []
        def f():
            v = memoryview(data)[1:]
            r = weakref.ref(v, lambda _: dead.append(1))
            return r
        for _ in range(50):
            r = f()
            gc.collect()
            self.assertIsNone(r())
        self.assertEqual(len(dead), 50)

    def test_step_and_errors(self):
        data = b"0123456789"
        def step():
            return memoryview(data)[::2]
        def rev():
            return memoryview(data)[::-1]
        def bad():
            return memoryview(data)["a":]
        for _ in range(N):
            self.assertEqual(bytes(step()), b"02468")
            self.assertEqual(bytes(rev()), data[::-1])
            with self.assertRaises(TypeError):
                bad()

    def test_index_objects(self):
        class I:
            def __init__(self, n):
                self.n = n
            def __index__(self):
                return self.n
        data = b"0123456789"
        def f(a, b):
            return memoryview(data)[a:b]
        for i in range(N):
            self.assertEqual(bytes(f(I(2), I(5))), b"234")
            self.assertEqual(bytes(f(True, None)), data[1:])

    def test_released_temporary(self):
        data = bytearray(b"abc")
        def f():
            m = memoryview(data)
            m.release()
            return m[1:]
        for _ in range(50):
            with self.assertRaises(ValueError):
                f()

    def test_hash_of_sub_view(self):
        data = b"hello world"
        def f(n):
            return hash(memoryview(data)[n:])
        for i in range(N):
            self.assertEqual(f(i % 4), hash(data[i % 4:]))


if __name__ == "__main__":
    unittest.main()
