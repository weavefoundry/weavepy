"""A property whose getter is native (a stream's closed, an exception's
args), a method called on an instance whose own names sit in a real
dictionary, and a for loop over an object whose __next__ is native: warm
code must see every later change (a shadowing name, a replaced class
attribute, a closed stream, an error from the step)."""

import io
import sys
import unittest

N = 400


class Raw(io.RawIOBase):
    def readable(self):
        return True

    def readinto(self, b):
        b[:2] = b"a\n"
        return 2


class Other(io.RawIOBase):
    pass


class TestNativeGetters(unittest.TestCase):
    def test_closed_follows_close(self):
        def closed(o):
            return o.closed

        r = Raw()
        for i in range(N):
            self.assertIs(closed(r), False)
        r.close()
        for i in range(N):
            self.assertIs(closed(r), True)

    def test_two_classes(self):
        def closed(o):
            return o.closed

        a, b = Raw(), Other()
        b.close()
        for i in range(N):
            self.assertIs(closed(a), False)
            self.assertIs(closed(b), True)

    def test_property_replaced_on_class(self):
        class R(io.RawIOBase):
            pass

        def closed(o):
            return o.closed

        r = R()
        for i in range(N):
            self.assertIs(closed(r), False)
        R.closed = property(lambda self: "mine")
        for i in range(N):
            self.assertEqual(closed(r), "mine")
        del R.closed
        for i in range(N):
            self.assertIs(closed(r), False)

    def test_instance_name_does_not_shadow(self):
        def closed(o):
            return o.closed

        r = Raw()
        for i in range(N):
            self.assertIs(closed(r), False)
        r.__dict__["closed"] = "shadow"
        for i in range(N):
            self.assertIs(closed(r), False)

    def test_getattr_hook_class(self):
        class R(io.RawIOBase):
            def __getattr__(self, name):
                if name.startswith("_"):
                    raise AttributeError(name)
                return "hook:" + name

        def read(o):
            return o.closed, o.missing

        r = R()
        for i in range(N):
            self.assertEqual(read(r), (False, "hook:missing"))

    def test_getattribute_class(self):
        class R(io.RawIOBase):
            def __getattribute__(self, name):
                if name == "closed":
                    return "seen"
                return super().__getattribute__(name)

        def closed(o):
            return o.closed

        r = R()
        for i in range(N):
            self.assertEqual(closed(r), "seen")

    def test_getter_raises(self):
        class Named(Raw):
            name = "n1"

        def name_of(f):
            return f.name

        f = io.BufferedReader(Named())
        for i in range(N):
            self.assertEqual(name_of(f), "n1")
        g = io.BufferedReader(Raw())
        for i in range(20):
            with self.assertRaises(AttributeError):
                name_of(g)
        self.assertEqual(name_of(f), "n1")

    def test_exception_fields(self):
        def fields(e):
            return e.args, e.__traceback__, e.__cause__

        e = ValueError("a", 2)
        for i in range(N):
            self.assertEqual(fields(e), (("a", 2), None, None))
        e.args = ("b",)
        self.assertEqual(fields(e), (("b",), None, None))

    def test_buffered_closed(self):
        def closed(f):
            return f.closed

        raw = Raw()
        f = io.BufferedReader(raw)
        for i in range(N):
            self.assertIs(closed(f), False)
        raw.close()
        for i in range(N):
            self.assertIs(closed(f), True)

    def test_traced_read(self):
        def closed(o):
            return o.closed

        r = Raw()
        for i in range(N):
            closed(r)
        events = []

        def tracer(frame, event, arg):
            events.append(event)
            return tracer

        sys.settrace(tracer)
        try:
            value = closed(r)
        finally:
            sys.settrace(None)
        self.assertIs(value, False)
        self.assertIn("call", events)
        self.assertIn("return", events)


class Plain:
    def get(self):
        return "class"

    def twice(self, x):
        return x * 2


class TestMethodsOverRealDicts(unittest.TestCase):
    def test_stream_method_shadowed(self):
        def line(f):
            return f.readline()

        f = io.BufferedReader(Raw())
        for i in range(N):
            self.assertEqual(line(f), b"a\n")
        f.readline = lambda: b"shadow"
        for i in range(N):
            self.assertEqual(line(f), b"shadow")
        del f.readline
        for i in range(N):
            self.assertEqual(line(f), b"a\n")

    def test_stream_subclass_method_replaced(self):
        class R(io.BufferedReader):
            pass

        def line(f):
            return f.readline()

        f = R(Raw())
        for i in range(N):
            self.assertEqual(line(f), b"a\n")
        R.readline = lambda self: b"class"
        for i in range(N):
            self.assertEqual(line(f), b"class")
        del R.readline
        for i in range(N):
            self.assertEqual(line(f), b"a\n")

    def test_assigned_dict(self):
        def get(o):
            return o.get()

        o = Plain()
        d = {"x": 1}
        o.__dict__ = d
        for i in range(N):
            self.assertEqual(get(o), "class")
        d["get"] = lambda: "dict"
        for i in range(N):
            self.assertEqual(get(o), "dict")
        del d["get"]
        for i in range(N):
            self.assertEqual(get(o), "class")

    def test_assigned_dict_two_instances(self):
        def twice(o, x):
            return o.twice(x)

        a, b = Plain(), Plain()
        a.__dict__ = {"k": 1}
        b.__dict__ = {"twice": lambda x: "b"}
        for i in range(N):
            self.assertEqual(twice(a, i), i * 2)
            self.assertEqual(twice(b, i), "b")

    def test_class_change_under_real_dict(self):
        class C:
            def m(self):
                return 1

        def call(o):
            return o.m()

        o = C()
        o.__dict__ = {"a": 1, "b": 2}
        for i in range(N):
            self.assertEqual(call(o), 1)
        C.m = lambda self: 2
        for i in range(N):
            self.assertEqual(call(o), 2)

    def test_dict_subclass_holder(self):
        class D(dict):
            pass

        def get(o):
            return o.get()

        o = Plain()
        d = D()
        o.__dict__ = d
        for i in range(N):
            self.assertEqual(get(o), "class")
        o.get = lambda: "own"
        for i in range(N):
            self.assertEqual(get(o), "own")

    def test_stringio_methods(self):
        def put(s, x):
            return s.write(x)

        s = io.StringIO()
        for i in range(N):
            self.assertEqual(put(s, "ab"), 2)
        self.assertEqual(s.getvalue(), "ab" * N)
        s.write = lambda x: "mine"
        for i in range(N):
            self.assertEqual(put(s, "ab"), "mine")


class TestNativeNextLoops(unittest.TestCase):
    def test_buffered_lines(self):
        def count(f):
            n = 0
            for line in f:
                n += len(line)
            return n

        for step in range(5):
            data = b"abc\n" * N
            self.assertEqual(count(io.BufferedReader(io.BytesIO(data))), 4 * N)

    def test_text_lines(self):
        def lines(f):
            out = []
            for line in f:
                out.append(line)
            return out

        for step in range(5):
            f = io.TextIOWrapper(io.BytesIO(b"x\ny\n" * N), encoding="ascii")
            self.assertEqual(lines(f), ["x\n", "y\n"] * N)

    def test_step_raises(self):
        class Boom(io.RawIOBase):
            n = 0

            def readable(self):
                return True

            def readinto(self, b):
                self.n += 1
                if self.n > N:
                    raise RuntimeError("no more")
                b[:2] = b"a\n"
                return 2

        def count(f):
            n = 0
            try:
                for line in f:
                    n += 1
            except RuntimeError as e:
                return n, str(e)
            return n, None

        got, msg = count(io.BufferedReader(Boom(), buffer_size=2))
        self.assertEqual(msg, "no more")
        self.assertTrue(got >= N - 1)

    def test_closed_mid_loop(self):
        def count(f, raw):
            n = 0
            for line in f:
                n += 1
                if n == N:
                    raw.close()
            return n

        raw = Raw()
        f = io.BufferedReader(raw, buffer_size=2)
        with self.assertRaises(ValueError):
            count(f, raw)

    def test_else_and_break(self):
        def find(f, want):
            for line in f:
                if line == want:
                    break
            else:
                return "end"
            return "found"

        data = b"".join(b"%d\n" % i for i in range(N))
        self.assertEqual(find(io.BufferedReader(io.BytesIO(data)), b"7\n"), "found")
        self.assertEqual(find(io.BufferedReader(io.BytesIO(data)), b"x\n"), "end")

    def test_traced_loop(self):
        def count(f):
            n = 0
            for line in f:
                n += 1
            return n

        data = b"a\n" * N
        self.assertEqual(count(io.BufferedReader(io.BytesIO(data))), N)
        lines = []

        def tracer(frame, event, arg):
            if event == "line":
                lines.append(frame.f_lineno)
            return tracer

        f = io.BufferedReader(io.BytesIO(b"a\n" * 5))
        sys.settrace(tracer)
        try:
            got = count(f)
        finally:
            sys.settrace(None)
        self.assertEqual(got, 5)
        self.assertTrue(len(lines) >= 12)

    def test_subclass_next(self):
        class R(io.BufferedReader):
            def __next__(self):
                line = super().__next__()
                return line.upper()

        def lines(f):
            return [line for line in f]

        data = b"ab\n" * N
        self.assertEqual(lines(R(io.BytesIO(data))), [b"AB\n"] * N)


if __name__ == "__main__":
    unittest.main()
