"""hashlib objects built and copied in loops (their attributes, method
loads on fresh instances, copies staying independent, blake2
parameters), HMAC over them, and the bytes padding methods (`ljust`,
`rjust`, `center`, `zfill`) including the cases that need no fill."""

import hashlib
import hmac
import unittest

N = 3000


class Hashers(unittest.TestCase):
    def test_attributes(self):
        for name, ds, bs in [
            ("md5", 16, 64),
            ("sha1", 20, 64),
            ("sha256", 32, 64),
            ("sha512", 64, 128),
            ("sha3_256", 32, 136),
            ("blake2b", 64, 128),
        ]:
            h = hashlib.new(name)
            self.assertEqual((h.name, h.digest_size, h.block_size), (name, ds, bs))
            c = h.copy()
            self.assertEqual((c.name, c.digest_size, c.block_size), (name, ds, bs))

    def test_fresh_instances_in_a_loop(self):
        want = hashlib.sha256(b"ab").hexdigest()
        out = []
        for i in range(N):
            h = hashlib.sha256()
            h.update(b"a")
            h.update(b"b")
            out.append(h.hexdigest())
        self.assertEqual(set(out), {want})
        self.assertEqual(
            [hashlib.md5(str(i).encode()).digest() for i in range(50)],
            [hashlib.new("md5", str(i).encode()).digest() for i in range(50)],
        )

    def test_copies_are_independent(self):
        base = hashlib.sha256(b"x")
        res = []
        for i in range(N):
            c = base.copy()
            c.update(str(i % 7).encode())
            res.append(c.hexdigest())
        self.assertEqual(base.hexdigest(), hashlib.sha256(b"x").hexdigest())
        for i in range(7):
            self.assertEqual(res[i], hashlib.sha256(b"x" + str(i).encode()).hexdigest())

    def test_sha3_copy(self):
        h = hashlib.sha3_224(b"abc")
        for i in range(100):
            c = h.copy()
        self.assertEqual(c.hexdigest(), hashlib.sha3_224(b"abc").hexdigest())
        self.assertEqual(c.name, "sha3_224")

    def test_blake2_parameters(self):
        for i in range(200):
            b = hashlib.blake2b(b"one", digest_size=20, key=b"k")
        self.assertEqual(b.digest_size, 20)
        self.assertEqual(len(b.digest()), 20)
        self.assertEqual(b.copy().digest(), b.digest())
        self.assertNotEqual(b.digest(), hashlib.blake2b(b"one", digest_size=20).digest())

    def test_attribute_errors(self):
        h = hashlib.sha256()
        with self.assertRaises(AttributeError):
            h.no_such_thing
        with self.assertRaises(AttributeError):
            hashlib.sha256().missing

    def test_hmac_in_a_loop(self):
        want = hmac.new(b"key", b"msg", "sha256").hexdigest()
        self.assertEqual(
            want, "2d93cbc1be167bcb1637a4a23cbff01a7878f0c50ee833954ea5221bb1b8c628"
        )
        got = set()
        for i in range(N // 10):
            got.add(hmac.new(b"key", b"msg", hashlib.sha256).hexdigest())
            h = hmac.new(b"key", digestmod=hashlib.sha256)
            h.update(b"m")
            h2 = h.copy()
            h2.update(b"sg")
            got.add(h2.hexdigest())
            self.assertEqual(h.name, "hmac-sha256")
        self.assertEqual(got, {want})
        self.assertEqual(
            hmac.new(b"k" * 200, b"msg", hashlib.sha512).digest(),
            hmac.digest(b"k" * 200, b"msg", "sha512"),
        )


class BytesPadding(unittest.TestCase):
    def test_no_fill_returns_exact_bytes_itself(self):
        b = b"abc"
        for r in (b.ljust(2), b.ljust(3), b.rjust(1), b.center(3), b.zfill(3)):
            self.assertIs(r, b)

    def test_subclass_and_bytearray_copy(self):
        class B(bytes):
            pass

        x = B(b"ab")
        for r in (x.ljust(1), x.rjust(2), x.center(0), x.zfill(1)):
            self.assertIs(type(r), bytes)
            self.assertEqual(r, b"ab")
        ba = bytearray(b"ab")
        for r in (ba.ljust(1), ba.rjust(2), ba.center(0), ba.zfill(1)):
            self.assertIs(type(r), bytearray)
            self.assertIsNot(r, ba)
            self.assertEqual(r, b"ab")

    def test_fills(self):
        out = []
        for i in range(N):
            out.append(b"key".ljust(64, b"\0"))
        self.assertEqual(out[-1], b"key" + b"\0" * 61)
        self.assertEqual(b"ab".ljust(5, b"-"), b"ab---")
        self.assertEqual(b"ab".rjust(5, b"-"), b"---ab")
        self.assertEqual(b"ab".center(5, b"-"), b"--ab-")
        self.assertEqual(b"ab".center(6, b"-"), b"--ab--")
        self.assertEqual(b"-7".zfill(5), b"-0007")
        self.assertEqual(bytearray(b"ab").ljust(4), bytearray(b"ab  "))
        self.assertEqual(memoryview(b"xy").tobytes().ljust(3, b"!"), b"xy!")
        with self.assertRaises(TypeError):
            b"ab".ljust(5, b"--")
        with self.assertRaises(TypeError):
            b"ab".ljust(5, "-")
        self.assertEqual(b"ab".ljust(-3), b"ab")


if __name__ == "__main__":
    unittest.main()
