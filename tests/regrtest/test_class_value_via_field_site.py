"""Class values read through instances in compiled pure helpers.

A helper like `ipaddress`'s `__contains__` reads `self.version`, a class
constant, at a site whose field cache holds only instances' own fields.
The site answers from the class value it read for the class's version.
Each case runs hot and must agree with CPython: instances that later
shadow the name, classes whose value changes, subclasses that override
it, two classes at one site, object-valued constants, and `ip in net`.
"""

import ipaddress
import unittest

N = 3000


class V4:
    version = 4
    tag = "four"

    def __init__(self, ip):
        self.ip = ip


class V6:
    __slots__ = ("ip",)
    version = 6
    tag = "six"

    def __init__(self, ip):
        self.ip = ip


class V4Sub(V4):
    version = 44


def same(a, b):
    return a.version == b.version


def info(a):
    return (a.version, a.tag)


class ClassValueViaFieldSiteTests(unittest.TestCase):
    def test_constants_and_two_classes(self):
        a, b, c = V4(1), V4(2), V6(3)

        def run():
            out = None
            for i in range(N):
                out = (same(a, b), same(a, c), same(c, c), info(a), info(c))
            return out

        self.assertEqual(run(), (True, False, True, (4, "four"), (6, "six")))

    def test_instance_shadows_later(self):
        a = V4(1)

        def run():
            out = []
            for i in range(N):
                if i == N // 2:
                    a.version = 5
                    a.tag = "shadow"
                out.append(info(a))
            return out[0], out[-1]

        self.assertEqual(run(), ((4, "four"), (5, "shadow")))
        del a.version

    def test_class_value_changes(self):
        class K:
            version = 1

        k = K()

        def read(o):
            return o.version

        def run():
            out = []
            for i in range(N):
                if i == N // 2:
                    K.version = 2
                out.append(read(k))
            return out[0], out[-1]

        self.assertEqual(run(), (1, 2))

    def test_subclass_override(self):
        a, s = V4(1), V4Sub(2)

        def run():
            out = None
            for i in range(N):
                out = (info(a), info(s), same(a, s))
            return out

        self.assertEqual(run(), ((4, "four"), (44, "four"), False))

    def test_ipaddress_contains(self):
        net = ipaddress.ip_network("10.0.0.0/8")
        net6 = ipaddress.ip_network("fe80::/10")
        ip4 = ipaddress.ip_address("10.1.2.3")
        out4 = ipaddress.ip_address("11.1.2.3")
        ip6 = ipaddress.ip_address("fe80::1")

        def run():
            out = None
            for i in range(N):
                out = (ip4 in net, out4 in net, ip6 in net, ip6 in net6, ip4 in net6)
            return out

        self.assertEqual(run(), (True, False, False, True, False))


if __name__ == "__main__":
    unittest.main()
