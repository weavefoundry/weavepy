"""Property getters read inside generator expressions that native code
steps, wide-int methods (`to_bytes`, `bit_length`) called from property
getters, and `OrderedDict` deletions and copies, including getters that
raise, classes that change between reads, receivers that alternate
between classes, missing keys, and subclasses."""

import collections
import unittest
import uuid

OD = collections.OrderedDict


class P:
    __slots__ = ('_v', 'w')

    def __init__(self, v):
        self._v = v
        self.w = v

    @property
    def v(self):
        return self._v


class Q:
    def __init__(self, v):
        self._v = v

    @property
    def v(self):
        return self._v * 10


class Raising:
    @property
    def v(self):
        raise ValueError('boom')


class U:
    __slots__ = ('int',)

    def __init__(self, i):
        self.int = i

    @property
    def raw(self):
        return self.int.to_bytes(16)

    @property
    def hex(self):
        return self.raw.hex()

    @property
    def bits(self):
        return self.int.bit_length()

    @property
    def count(self):
        return self.int.bit_count()


WIDE = 0x12345678123456781234567812345678


class GeneratorPropertyTest(unittest.TestCase):
    def test_sum_list_any(self):
        objs = [P(i) for i in range(30)]
        for _ in range(300):
            self.assertEqual(sum(o.v for o in objs), 435)
            self.assertEqual(list(o.v for o in objs), list(range(30)))
            self.assertFalse(any(o.v > 100 for o in objs))
            self.assertEqual(dict((o.v, o.w) for o in objs)[7], 7)

    def test_alternating_classes(self):
        objs = [P(i) if i % 2 else Q(i) for i in range(20)]
        want = sum(i if i % 2 else i * 10 for i in range(20))
        for _ in range(300):
            self.assertEqual(sum(o.v for o in objs), want)

    def test_class_changes(self):
        class R:
            def __init__(self, v):
                self._v = v

            @property
            def v(self):
                return self._v

        objs = [R(i) for i in range(10)]
        for _ in range(200):
            self.assertEqual(sum(o.v for o in objs), 45)
        R.v = property(lambda self: -self._v)
        self.assertEqual(sum(o.v for o in objs), -45)
        del R.v
        R.v = 7
        self.assertEqual(sum(o.v for o in objs), 70)

    def test_getter_raises(self):
        objs = [P(1)] * 50 + [Raising()]
        for _ in range(100):
            self.assertEqual(sum(o.v for o in objs[:50]), 50)
        with self.assertRaises(ValueError):
            sum(o.v for o in objs)

    def test_instance_shadowing_not_allowed(self):
        # A property is a data descriptor: an instance dict entry of the
        # same name never wins.
        objs = [Q(i) for i in range(5)]
        for _ in range(200):
            self.assertEqual(sum(o.v for o in objs), 100)
        objs[0].__dict__['v'] = 1000
        self.assertEqual(sum(o.v for o in objs), 100)


class WideIntMethodTest(unittest.TestCase):
    def test_wide_receivers(self):
        u = U(WIDE)
        want = WIDE.to_bytes(16)
        for _ in range(500):
            self.assertEqual(u.raw, want)
            self.assertEqual(u.hex, want.hex())
            self.assertEqual(u.bits, WIDE.bit_length())
            self.assertEqual(u.count, bin(WIDE).count('1'))

    def test_mixed_widths(self):
        us = [U(5), U(WIDE), U(-(2 ** 70)), U(0)]
        for _ in range(300):
            self.assertEqual([u.bits for u in us],
                             [3, WIDE.bit_length(), 71, 0])
        self.assertEqual(U(1).raw, (1).to_bytes(16))

    def test_overflow_raises(self):
        u = U(2 ** 130)
        for _ in range(3):
            with self.assertRaises(OverflowError):
                u.raw
        ok = U(WIDE)
        for _ in range(300):
            self.assertEqual(ok.raw, WIDE.to_bytes(16))
        with self.assertRaises(OverflowError):
            u.raw
        with self.assertRaises(OverflowError):
            U(-WIDE).raw

    def test_uuid(self):
        u = uuid.UUID('12345678123456781234567812345678')
        for _ in range(500):
            self.assertEqual(u.hex, '12345678123456781234567812345678')
            self.assertEqual(str(u), '12345678-1234-5678-1234-567812345678')
            self.assertEqual(u.bytes, bytes.fromhex(u.hex))


class Key:
    def __init__(self, v):
        self.v = v

    def __hash__(self):
        return hash(self.v)

    def __eq__(self, other):
        return isinstance(other, Key) and other.v == self.v


class OrderedDictDeleteCopyTest(unittest.TestCase):
    def test_delete_in_loop(self):
        od = OD(a=1, b=2)
        for i in range(500):
            od['c'] = i
            del od['c']
            od[i] = i
            del od[i]
        self.assertEqual(list(od.items()), [('a', 1), ('b', 2)])
        od['c'] = 3
        od.move_to_end('a')
        self.assertEqual(list(od), ['b', 'c', 'a'])

    def test_delete_missing(self):
        od = OD(a=1)
        for _ in range(300):
            od['x'] = 1
            del od['x']
        for key in ('x', 5, Key(1)):
            with self.assertRaises(KeyError) as cm:
                del od[key]
            self.assertIs(cm.exception.args[0], key)
        self.assertEqual(list(od.items()), [('a', 1)])

    def test_delete_other_keys(self):
        od = OD()
        for i in range(300):
            od[Key(i)] = i
            od[(i, i)] = i
            del od[Key(i)]
            del od[(i, i)]
        self.assertEqual(len(od), 0)
        self.assertEqual(list(od), [])

    def test_delete_before_order(self):
        od = OD()
        dict.__setitem__(od, 'k', 1)
        del od['k']
        self.assertEqual(dict(od), {})

    def test_subclass_delitem(self):
        seen = []

        class Sub(OD):
            def __delitem__(self, key):
                seen.append(key)
                super().__delitem__(key)

        s = Sub(a=1)
        for i in range(300):
            s['b'] = i
            del s['b']
        self.assertEqual(len(seen), 300)
        self.assertEqual(list(s), ['a'])

    def test_deleted_value_finalizer(self):
        log = []

        class Fin:
            def __del__(self):
                log.append(1)

        od = OD()
        for _ in range(300):
            od['f'] = Fin()
            del od['f']
        self.assertEqual(len(log), 300)

    def test_copy_exact(self):
        od = OD(a=1, b=[2], c=3)
        od.move_to_end('a')
        for _ in range(300):
            c = od.copy()
            self.assertIs(type(c), OD)
            self.assertEqual(list(c.items()), list(od.items()))
            self.assertIs(c['b'], od['b'])
        c['z'] = 1
        self.assertNotIn('z', od)
        del c['c']
        self.assertIn('c', od)
        self.assertEqual(OD().copy(), OD())
        mixed = OD([(Key(1), 1), ((2, 3), 2), ('s', 3)])
        self.assertEqual(list(mixed.copy().items()), list(mixed.items()))

    def test_copy_subclass(self):
        class Sub(OD):
            def __setitem__(self, key, value):
                super().__setitem__(key, value * 2)

        s = Sub()
        OD.__setitem__(s, 'a', 1)
        for _ in range(100):
            c = s.copy()
            self.assertIs(type(c), Sub)
            self.assertEqual(c['a'], 2)
        self.assertEqual(OD.copy(s)['a'], 2)


if __name__ == '__main__':
    unittest.main()
