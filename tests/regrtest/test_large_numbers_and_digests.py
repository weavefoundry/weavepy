"""Arithmetic on large numbers, key derivation, and the like, against
plain definitions of each.
"""

import array
import collections
import decimal
import hashlib
import itertools
import json
import marshal
import math
import random
import unittest
import zlib

SIZES = (1, 30, 53, 62, 63, 64, 65, 127, 128, 129, 192, 193, 700, 3000)


def euclid(a, b):
    while b:
        a, b = b, a % b
    return a


class Integers(unittest.TestCase):
    def setUp(self):
        self.rng = random.Random(7)

    def pick(self, sizes=SIZES):
        return self.rng.getrandbits(self.rng.choice(sizes))

    def test_gcd_and_lcm(self):
        for t in range(600):
            c = self.pick((1, 40, 64, 200))
            a, b = self.pick() * c, self.pick() * c
            if t % 7 == 0:
                a, b = 1, 1
                for _ in range(self.rng.choice((60, 90, 800))):
                    a, b = b, a + b
            g = math.gcd(a, -b)
            self.assertEqual(g, euclid(a, b))
            if g:
                self.assertEqual(math.lcm(-a, b), a // g * b)

    def test_isqrt(self):
        for t in range(1200):
            n = self.pick()
            if t % 3 == 0:
                n = max(0, n * n + self.rng.choice((0, 1, -1)))
            r = math.isqrt(n)
            self.assertTrue(r * r <= n < (r + 1) ** 2)

    def test_counting(self):
        row = [1]
        for n in range(1, 150):
            row = [1] + [x + y for x, y in zip(row, row[1:])] + [1]
            self.assertEqual([math.comb(n, k) for k in range(n + 1)], row)
        for n, k in ((1000, 500), (4096, 64), (4097, 65), (10**15, 100),
                     (2**63 + 5, 40), (2**64 - 1, 33), (2**70, 50), (9999, 9000)):
            down = math.prod(range(n, n - min(k, n - k), -1))
            under = math.factorial(min(k, n - k))
            self.assertEqual(math.comb(n, k), down // under)
            m = min(k, 300)
            self.assertEqual(math.perm(n, m), math.prod(range(n, n - m, -1)))

    def test_division(self):
        for _ in range(1500):
            a, b = self.pick() - self.pick(), self.pick() - self.pick()
            if not b:
                continue
            q, r = divmod(a, b)
            self.assertEqual((a // b, a % b), (q, r))
            self.assertEqual(q * b + r, a)
            self.assertTrue(0 <= r < b or b < r <= 0)

    def test_division_at_the_edges(self):
        edges = [0, 1, 2, 2**31, 2**32, 2**53, 2**63 - 1, 2**63, 2**64 - 1, 2**64, 2**65, 10**30]
        edges += [-n for n in edges]
        for a in edges:
            for b in edges:
                if b:
                    q, r = divmod(a, b)
                    self.assertEqual((a // b, a % b), (q, r))
                    self.assertEqual(q * b + r, a)
                    self.assertTrue(0 <= r < b or b < r <= 0)

    def test_modular_powers(self):
        for _ in range(300):
            a, m = self.pick() - self.pick(), self.pick() - self.pick()
            if not m:
                continue
            e = self.rng.randrange(40)
            self.assertEqual(pow(a, e, m), a**e % m)
            if math.gcd(a, m) == 1:
                inverse = pow(a, -1, m)
                self.assertEqual(a * inverse % m, 1 % m)
                self.assertEqual(pow(a, -3, m), inverse**3 % m)
            else:
                with self.assertRaises(ValueError):
                    pow(a, -1, m)
        with self.assertRaises(ValueError):
            pow(2, 5, 0)

    def test_sorting(self):
        xs = [self.pick() - self.pick() for _ in range(500)]
        got = sorted(xs)
        self.assertTrue(all(a <= b for a, b in itertools.pairwise(got)))
        self.assertEqual(collections.Counter(got), collections.Counter(xs))
        bs = [bytes(self.rng.choices(b"ab\0\xff", k=self.rng.randrange(6))) for _ in range(500)]
        self.assertEqual([list(b) for b in sorted(bs)], sorted(list(b) for b in bs))

    def test_sums(self):
        self.assertEqual(sum([1 + 2j] * 5), 5 + 10j)
        self.assertEqual(sum([1, 2.5, 1j, True]), 4.5 + 1j)
        self.assertEqual(sum([1j, 2**70]), 2**70 + 1j)
        self.assertEqual(sum((1j,), 5), 5 + 1j)
        self.assertEqual(sum([2**62] * 5), 5 * 2**62)


class Decimals(unittest.TestCase):
    def test_against_integers(self):
        D = decimal.Decimal
        rng = random.Random(3)
        for digits in (30, 900, 4300, 5000, 20000):
            with decimal.localcontext() as c:
                c.prec = 3 * digits
                a = rng.randrange(10**(digits - 1), 10**digits)
                b = rng.randrange(10**(digits // 2), 10**(digits // 2 + 1))
                with decimal.localcontext(prec=3 * digits):
                    x, y = D(a), D(b)
                    self.assertTrue(x * y == a * b)
                    self.assertTrue(x + y == a + b and y - x == b - a)
                    self.assertTrue(x // y == a // b and x % y == a % b)
                    self.assertEqual(x.adjusted(), digits - 1)
                    self.assertEqual(int(x), a)
                    self.assertTrue((x * x).sqrt() == x)
                    self.assertTrue(D(10) ** digits - 1 == D("9" * digits))
                    self.assertEqual(str(D(10) ** -digits + 1),
                                     "1." + "0" * (digits - 1) + "1")

    def test_rounding(self):
        D = decimal.Decimal
        text = "7" * 6000
        for rounding, last in ((decimal.ROUND_DOWN, "7"), (decimal.ROUND_UP, "8"),
                               (decimal.ROUND_HALF_EVEN, "8")):
            with decimal.localcontext(prec=5000, rounding=rounding):
                r = str(+D(text))
                self.assertEqual(r, "7." + "7" * 4998 + last + "E+5999")


class Digests(unittest.TestCase):
    def test_pbkdf2(self):
        def slow(name, password, salt, rounds, size):
            def prf(message):
                block = hashlib.new(name).block_size
                key = password if len(password) <= block else hashlib.new(name, password).digest()
                key = key.ljust(block, b"\0")
                inner = hashlib.new(name, bytes(k ^ 0x36 for k in key) + message).digest()
                return hashlib.new(name, bytes(k ^ 0x5C for k in key) + inner).digest()

            out = b""
            for i in itertools.count(1):
                if len(out) >= size:
                    return out[:size]
                u = t = prf(salt + i.to_bytes(4, "big"))
                for _ in range(rounds - 1):
                    u = prf(u)
                    t = bytes(x ^ y for x, y in zip(t, u))
                out += t

        for name in ("md5", "sha1", "sha224", "sha256", "sha384", "sha512", "sha3_256"):
            size = hashlib.new(name).digest_size
            for password in (b"", b"password", b"p" * 200):
                self.assertEqual(hashlib.pbkdf2_hmac(name, password, b"salt", 3),
                                 slow(name, password, b"salt", 3, size))
            self.assertEqual(
                hashlib.pbkdf2_hmac(hash_name=name, password=b"x", salt=b"", iterations=2, dklen=99),
                slow(name, b"x", b"", 2, 99))
        for bad in (dict(iterations=0), dict(dklen=0), dict(hash_name="none")):
            args = dict(hash_name="sha1", password=b"", salt=b"", iterations=1) | bad
            with self.assertRaises(ValueError):
                hashlib.pbkdf2_hmac(**args)

    @unittest.skipUnless(hasattr(hashlib, "scrypt"), "OpenSSL has no scrypt")
    def test_scrypt(self):
        # (RFC 7914, section 12.)
        self.assertEqual(
            hashlib.scrypt(b"", salt=b"", n=16, r=1, p=1).hex(),
            "77d6576238657b203b19ca42c18a0497f16b4844e3074ae8dfdffa3fede21442"
            "fcd0069ded0948f8326a753a0fc81f17e8d3e0fb2e0d3628cf35e20c38d18906")
        self.assertEqual(
            hashlib.scrypt(b"password", salt=b"NaCl", n=1024, r=8, p=16, dklen=24).hex(),
            "fdbabe1c9d3472007856e7190d01e9fe7c6ad7cbc8237830")
        for bad in (dict(n=3), dict(n=1), dict(maxmem=-1), dict(dklen=0), dict(n=2**15, r=8)):
            with self.assertRaises(ValueError):
                hashlib.scrypt(b"", **(dict(salt=b"", n=2, r=1, p=1) | bad))

    def test_adler32(self):
        rng = random.Random(1)
        data = rng.randbytes(12000)
        for n in (0, 1, 15, 16, 33, 5551, 5552, 5553, 12000):
            a, b = 1, 0
            for x in data[:n]:
                a = (a + x) % 65521
                b = (b + a) % 65521
            self.assertEqual(zlib.adler32(data[:n]), b << 16 | a)
            self.assertEqual(zlib.adler32(data[n:], zlib.adler32(data[:n])), zlib.adler32(data))

    def test_byteswap(self):
        for code in "bBhHiIlLqQfd":
            a = array.array(code, [1, 2, 3, 100])
            z = a.itemsize
            raw = a.tobytes()
            a.byteswap()
            self.assertEqual(a.tobytes(), b"".join(
                raw[i:i + z][::-1] for i in range(0, len(raw), z)))
            a.byteswap()
            self.assertEqual(a.tolist(), [1, 2, 3, 100])


class Containers(unittest.TestCase):
    def test_marshal(self):
        shared, text = [1, 2], "text" * 3
        value = (shared, shared, text, text, 1.5, 2**80, None, b"x", {1: (2, [])},
                 {1, 2}, frozenset("a"), 1j, True, ...)
        for version in range(5):
            got = marshal.loads(marshal.dumps(value, version))
            self.assertEqual(got, value)
            if version >= 3:
                self.assertIs(got[0], got[1])
                self.assertIs(got[2], got[3])
        loop = []
        loop.append(loop)
        got = marshal.loads(marshal.dumps(loop))
        self.assertIs(got[0], got)
        rows = [(i, i / 2, str(i), -i, [i], 1 << i % 90) for i in range(2000)]
        self.assertEqual(marshal.loads(marshal.dumps(rows)), rows)

    def test_json_places(self):
        for text, message in (
                ('"a\\', "Unterminated string starting at: line 1 column 1 (char 0)"),
                ('"a\\x"', "Invalid \\escape: line 1 column 3 (char 2)"),
                ('["\u00e9", "a\nb"]', "Invalid control character at: line 1 column 9 (char 8)"),
                ('"a\\u12"', "Invalid \\uXXXX escape: line 1 column 4 (char 3)")):
            with self.assertRaises(json.JSONDecodeError) as cm:
                json.loads(text)
            self.assertEqual(str(cm.exception), message)
        self.assertEqual(json.loads('"\\ud83d\\ude00\\u00e9\\n\\/"'), "\U0001f600\u00e9\n/")

    def test_deque_rotate(self):
        for size in (0, 1, 7, 64, 65, 1000):
            for maxlen in (None, size + 3):
                d = collections.deque(range(size), maxlen)
                model = list(range(size))
                for n in (1, -1, 3, 65, -200, 10**20, size, -size, 0):
                    if not -2**63 <= n < 2**63:
                        with self.assertRaises(OverflowError):
                            d.rotate(n)
                        continue
                    d.rotate(n)
                    if size:
                        model = model[-(n % size):] + model[:-(n % size)] if n % size else model
                    self.assertEqual(list(d), model)
                    d.append(-1)
                    self.assertEqual(d.pop(), -1)

    def test_ordered_dict_update(self):
        Table = type("Table", (dict,), {})
        Lower = type("Lower", (dict,), {"__getitem__": lambda s, k: "L", "keys": lambda s: ["q"]})
        pairs = [(k, k * 2) for k in "cab"]
        for make in (lambda: iter(pairs), lambda: list(pairs), lambda: dict(pairs),
                     lambda: Table(pairs), lambda: collections.defaultdict(int, pairs),
                     lambda: collections.OrderedDict(pairs), lambda: dict(pairs).items(),
                     lambda: (list(p) for p in pairs), lambda: map(tuple, pairs)):
            od = collections.OrderedDict(a=0, z=1)
            od.update(make())
            self.assertEqual(list(od.items()), [("a", "aa"), ("z", 1), ("c", "cc"), ("b", "bb")])
        od.update(Lower(x=1))
        self.assertEqual(od["q"], "L")
        self.assertNotIn("x", od)
        for bad, kind in (([1], TypeError), ([(1, 2, 3)], ValueError), (iter([("a", 1), 5]), TypeError)):
            with self.assertRaises(kind):
                od.update(bad)
        self.assertEqual(od["a"], 1)

    def test_big_keys(self):
        d = {}
        for i in range(300):
            k = 2**70 + i % 5
            self.assertEqual(d.setdefault(k, i), i % 5 if i >= 5 else i)
            self.assertEqual(d.setdefault((k, "x"), 1), 1)
        self.assertEqual(len(d), 10)
        self.assertEqual(d.pop(2**70), 0)
        self.assertIsNone(d.pop(2**70, None))
        d[2.0**70] = "float"
        self.assertEqual(d.setdefault(2**70), "float")
        self.assertEqual(d.pop(2**70), "float")


if __name__ == "__main__":
    unittest.main()
