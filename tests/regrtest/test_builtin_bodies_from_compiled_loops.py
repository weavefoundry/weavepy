"""Builtins whose bodies compiled loops run directly (the hash
constructors, `zlib`'s functions, `sys.audit`, `warnings`' lock), and
module attribute stores from a loop: results, a hook that runs Python
and reads the calling frame, `catch_warnings` restoring the filters and
recording, and a store whose displaced value dies."""

import hashlib
import sys
import types
import unittest
import warnings
import zlib

N = 3000


class BuiltinBodies(unittest.TestCase):
    def test_hashes_and_zlib(self):
        want = (
            hashlib.md5(b"hello").hexdigest(),
            hashlib.sha1(b"hello").hexdigest(),
            hashlib.sha256(b"hello").hexdigest(),
            zlib.crc32(b"hello"),
            zlib.adler32(b"hello"),
        )
        for i in range(N):
            got = (
                hashlib.md5(b"hello").hexdigest(),
                hashlib.sha1(b"hello").hexdigest(),
                hashlib.sha256(b"hello").hexdigest(),
                zlib.crc32(b"hello"),
                zlib.adler32(b"hello"),
            )
            self.assertEqual(got, want)
            self.assertEqual(zlib.decompress(zlib.compress(b"abc" * 10)), b"abc" * 10)
        with self.assertRaises(TypeError):
            for i in range(N):
                hashlib.md5("text")

    def test_audit_hook_sees_caller(self):
        seen = []

        def hook(event, args):
            if event == "test.builtin_bodies":
                seen.append((args, sys._getframe(1).f_code.co_name))

        sys.addaudithook(hook)

        def loop():
            for i in range(N):
                sys.audit("test.builtin_bodies", i)

        loop()
        self.assertEqual(len(seen), N)
        self.assertEqual(seen[-1], ((N - 1,), "loop"))

    def test_catch_warnings(self):
        before = warnings.filters[:]
        for i in range(N):
            with warnings.catch_warnings(record=True) as log:
                warnings.simplefilter("always")
                warnings.warn("w%d" % (i % 3))
            self.assertEqual(len(log), 1)
            self.assertEqual(str(log[0].message), "w%d" % (i % 3))
        self.assertEqual(warnings.filters, before)
        for i in range(N):
            with warnings.catch_warnings():
                pass
        self.assertEqual(warnings.filters, before)

    def test_module_stores(self):
        m = types.ModuleType("m")
        m.x = None
        dead = []

        class Probe:
            def __init__(self, i):
                self.i = i

            def __del__(self):
                dead.append(self.i)

        for i in range(N):
            m.x = i
            m.y = [i]
        self.assertEqual((m.x, m.y), (N - 1, [N - 1]))
        for i in range(5):
            m.x = Probe(i)
        self.assertEqual(dead, [0, 1, 2, 3])


if __name__ == "__main__":
    unittest.main()
