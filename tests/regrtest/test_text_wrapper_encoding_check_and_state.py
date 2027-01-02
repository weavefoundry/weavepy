"""io.TextIOWrapper construction checks its encoding against the codec
registry (a name looked up before answers from the registry's memo), and
keeps its state across reconstruction, writes, flushes and close, in
loops long enough for every tier."""

import codecs
import io
import unittest

N = 2000


class EncodingCheck(unittest.TestCase):
    def test_common_spellings(self):
        for enc in ("utf-8", "UTF-8", "utf8", "latin-1", "ascii", "utf-16"):
            for _ in range(N // 10):
                b = io.BytesIO()
                t = io.TextIOWrapper(b, encoding=enc)
                t.write("abc")
                t.flush()
                self.assertEqual(b.getvalue(), "abc".encode(enc))
                self.assertEqual(t.encoding, enc)

    def test_binary_codec_rejected_after_lookup(self):
        codecs.lookup("hex")
        codecs.lookup("base64")
        for _ in range(N // 10):
            for enc in ("hex", "base64"):
                with self.assertRaises(LookupError) as cm:
                    io.TextIOWrapper(io.BytesIO(), encoding=enc)
                self.assertIn("not a text encoding", str(cm.exception))

    def test_unknown_encoding(self):
        for _ in range(N // 10):
            with self.assertRaises(LookupError):
                io.TextIOWrapper(io.BytesIO(), encoding="no-such-codec-xyz")

    def test_registered_search_function(self):
        utf8 = codecs.lookup("utf-8")

        def search(name):
            if name == "wp_text_twin":
                return codecs.CodecInfo(
                    utf8.encode,
                    utf8.decode,
                    name="wp_text_twin",
                    incrementalencoder=utf8.incrementalencoder,
                    incrementaldecoder=utf8.incrementaldecoder,
                )
            if name == "wp_bytes_only":
                return codecs.CodecInfo(
                    utf8.encode,
                    utf8.decode,
                    name="wp_bytes_only",
                    _is_text_encoding=False,
                )
            return None

        codecs.register(search)
        try:
            for _ in range(N // 10):
                b = io.BytesIO()
                t = io.TextIOWrapper(b, encoding="wp_text_twin")
                t.write("hi")
                t.flush()
                self.assertEqual(b.getvalue(), b"hi")
                with self.assertRaises(LookupError):
                    io.TextIOWrapper(io.BytesIO(), encoding="wp_bytes_only")
        finally:
            codecs.unregister(search)
        with self.assertRaises(LookupError):
            io.TextIOWrapper(io.BytesIO(), encoding="wp_bytes_only")

    def test_flag_from_a_property(self):
        utf8 = codecs.lookup("utf-8")
        calls = []

        class Info(codecs.CodecInfo):
            @property
            def _is_text_encoding(self):
                calls.append(1)
                return False

        def search(name):
            if name == "wp_prop_codec":
                return Info(utf8.encode, utf8.decode, name="wp_prop_codec")
            return None

        codecs.register(search)
        try:
            for _ in range(N // 10):
                with self.assertRaises(LookupError):
                    io.TextIOWrapper(io.BytesIO(), encoding="wp_prop_codec")
            self.assertGreaterEqual(len(calls), N // 10)
        finally:
            codecs.unregister(search)

    def test_open_with_encoding(self):
        import os
        import tempfile

        fd, path = tempfile.mkstemp()
        os.close(fd)
        try:
            for _ in range(N // 10):
                with open(path, "w", encoding="utf-8") as f:
                    f.write("café")
                with open(path, encoding="utf-8") as f:
                    self.assertEqual(f.read(), "café")
            with self.assertRaises(LookupError):
                open(path, "w", encoding="hex")
        finally:
            os.unlink(path)


class State(unittest.TestCase):
    def test_write_flush_close(self):
        for i in range(N):
            b = io.BytesIO()
            t = io.TextIOWrapper(b, encoding="utf-8", newline="\r\n")
            self.assertEqual(t.write("a\nb"), 3)
            self.assertEqual(t.write("é"), 1)
            t.flush()
            self.assertEqual(b.getvalue(), "a\r\nbé".encode())
            self.assertFalse(t.closed)
            self.assertFalse(t.line_buffering)
            t.close()
            self.assertTrue(t.closed)
            self.assertTrue(b.closed)

    def test_newline_modes_on_write(self):
        cases = [
            (None, b"x\ny\rz"),
            ("", b"x\ny\rz"),
            ("\n", b"x\ny\rz"),
            ("\r", b"x\ry\rz"),
            ("\r\n", b"x\r\ny\rz"),
        ]
        for _ in range(N // 10):
            for nl, want in cases:
                b = io.BytesIO()
                t = io.TextIOWrapper(b, encoding="ascii", newline=nl)
                t.write("x\ny\rz")
                t.flush()
                self.assertEqual(b.getvalue(), want, nl)

    def test_reinit_and_reconfigure(self):
        for _ in range(N // 4):
            b = io.BytesIO()
            t = io.TextIOWrapper(b, encoding="utf-8")
            t.write("one")
            t.flush()
            t.__init__(b, encoding="latin-1", line_buffering=True)
            self.assertEqual(t.encoding, "latin-1")
            self.assertTrue(t.line_buffering)
            t.write("é\n")
            self.assertEqual(b.getvalue(), b"one\xe9\n")
            t.reconfigure(line_buffering=False, write_through=True)
            self.assertFalse(t.line_buffering)
            self.assertTrue(t.write_through)
            t.write("z")
            self.assertEqual(b.getvalue(), b"one\xe9\nz")

    def test_failed_reinit_leaves_uninitialized(self):
        b = io.BytesIO()
        t = io.TextIOWrapper(b, encoding="utf-8")
        with self.assertRaises(ValueError):
            t.__init__(b, newline="xyzzy")
        with self.assertRaises(ValueError):
            t.write("x")

    def test_subclass_with_attributes(self):
        class T(io.TextIOWrapper):
            pass

        for _ in range(N // 4):
            b = io.BytesIO()
            t = T(b, encoding="utf-8")
            t.extra = 1
            t.write("ok")
            t.flush()
            self.assertEqual(b.getvalue(), b"ok")
            self.assertEqual(t.extra, 1)
            self.assertEqual(t.encoding, "utf-8")

    def test_bom_written_once(self):
        for _ in range(N // 10):
            b = io.BytesIO()
            t = io.TextIOWrapper(b, encoding="utf-16")
            t.write("a")
            t.write("b")
            t.flush()
            self.assertEqual(b.getvalue(), "ab".encode("utf-16"))

    def test_buffer_replaced_value_dropped(self):
        dropped = []

        class Buf(io.BytesIO):
            def __del__(self):
                dropped.append(1)

        for _ in range(N // 10):
            t = io.TextIOWrapper(Buf(), encoding="utf-8")
            t.write("x")
            t.__init__(io.BytesIO(), encoding="utf-8")
            t.write("y")
            t.flush()
            self.assertEqual(t.buffer.getvalue(), b"y")
        self.assertGreaterEqual(len(dropped), N // 10 - 1)


if __name__ == "__main__":
    unittest.main()
