"""The `decimal` context operations that run natively.

`Context.__init__`, `Context.__setattr__`, `Context.copy`, `clear_flags`
and `clear_traps`, `setcontext`, the signal mappings' item reads and
writes, and `Decimal.sqrt` and `Decimal.fma` each have a native half for
the ordinary case and keep the Python method for everything else (a value
to convert, an error to raise, a subclass). These tests pin both halves:
the values stored, every error and its type, the sharing and independence
of the flag and trap mappings, and that a change to a context takes effect
in the next operation, in hot loops too.
"""

import copy
import decimal
import hashlib
import pickle
import threading
import unittest
from decimal import (
    BasicContext,
    Clamped,
    Context,
    Decimal,
    DefaultContext,
    DivisionByZero,
    ExtendedContext,
    Inexact,
    InvalidOperation,
    Overflow,
    Rounded,
    Subnormal,
    Underflow,
    getcontext,
    localcontext,
    setcontext,
)

N = 3000
ONE, THREE = Decimal(1), Decimal(3)


class KeepContext(unittest.TestCase):
    def setUp(self):
        self.saved = getcontext()
        setcontext(Context())

    def tearDown(self):
        setcontext(self.saved)


class Construction(KeepContext):
    def test_defaults_come_from_the_default_context(self):
        c = Context()
        d = DefaultContext
        self.assertEqual(
            (c.prec, c.rounding, c.Emin, c.Emax, c.capitals, c.clamp),
            (d.prec, d.rounding, d.Emin, d.Emax, d.capitals, d.clamp),
        )
        self.assertEqual(dict(c.traps), dict(d.traps))
        self.assertIsNot(c.traps, d.traps)
        self.assertFalse(any(c.flags.values()))
        old = d.prec
        try:
            d.prec = 11
            self.assertEqual(Context().prec, 11)
            self.assertEqual(Context(prec=7).prec, 7)
        finally:
            d.prec = old
        self.assertEqual(Context().prec, old)

    def test_arguments(self):
        c = Context(9, decimal.ROUND_DOWN, -50, 60, 0, 1)
        self.assertEqual(
            (c.prec, c.rounding, c.Emin, c.Emax, c.capitals, c.clamp),
            (9, decimal.ROUND_DOWN, -50, 60, 0, 1),
        )
        c = Context(Emax=77, prec=3, clamp=1)
        self.assertEqual((c.prec, c.Emax, c.clamp), (3, 77, 1))
        self.assertEqual(c.rounding, DefaultContext.rounding)
        self.assertEqual(Context(prec=None, rounding=None).prec, DefaultContext.prec)

    def test_signal_lists(self):
        c = Context(flags=[Inexact, Rounded], traps=[Overflow])
        self.assertEqual([s for s, v in c.flags.items() if v], [Inexact, Rounded])
        self.assertEqual([s for s, v in c.traps.items() if v], [Overflow])
        self.assertEqual(len(c.flags), 9)
        self.assertEqual(list(c.flags), list(c.traps))
        empty = Context(flags=[], traps=[])
        self.assertFalse(any(empty.flags.values()) or any(empty.traps.values()))
        with self.assertRaises(KeyError):
            Context(traps=[Overflow, ArithmeticError])
        with self.assertRaises(TypeError):
            Context(traps=(Overflow,))

    def test_signal_mappings(self):
        base = Context()
        given = dict.fromkeys(base.flags, 0)
        given[Inexact] = 1
        c = Context(flags=given)
        self.assertTrue(c.flags[Inexact])
        given[Rounded] = 1
        self.assertFalse(c.flags[Rounded])
        again = Context(flags=c.flags, traps=c.traps)
        self.assertEqual(dict(again.flags), dict(c.flags))
        self.assertEqual(dict(again.traps), dict(c.traps))
        with self.assertRaises(KeyError):
            Context(flags={Inexact: 1})
        with self.assertRaises(KeyError):
            Context(flags=dict(given, extra=1))

    def test_flag_values_are_bools(self):
        c = Context()
        self.assertIs(c.flags[Inexact], False)
        self.assertIs(c.traps[Overflow], True)
        self.assertIs(c.traps[Inexact], False)
        trapping = Context(traps=[Inexact])
        self.assertIs(trapping.traps[Inexact], True)
        self.assertIs(getcontext().flags[Rounded], False)

    def test_bad_values(self):
        for kw, exc in (
            (dict(prec=0), ValueError),
            (dict(prec=-3), ValueError),
            (dict(prec="9"), TypeError),
            (dict(prec=1.5), TypeError),
            (dict(prec=10**30), OverflowError),
            (dict(Emin=1), ValueError),
            (dict(Emax=-1), ValueError),
            (dict(capitals=2), ValueError),
            (dict(clamp=-1), ValueError),
            (dict(rounding="ROUND_SIDEWAYS"), TypeError),
            (dict(rounding=3), TypeError),
            (dict(flags=3), TypeError),
        ):
            with self.assertRaises(exc, msg=kw):
                Context(**kw)
        with self.assertRaises(TypeError):
            Context(1, 2, 3, 4, 5, 6, 7, 8, 9)
        with self.assertRaises(TypeError):
            Context(precision=3)

    def test_bool_counts_as_an_int(self):
        c = Context(prec=True, capitals=False)
        self.assertEqual((c.prec, c.capitals), (1, 0))
        self.assertEqual(str(c.divide(ONE, THREE)), "0.3")

    def test_subclass_and_reinitialization(self):
        class Wide(Context):
            def __init__(self, extra, **kw):
                super().__init__(**kw)
                self.extra_seen = extra

            def __setattr__(self, name, value):
                if name == "extra_seen":
                    object.__setattr__(self, name, value)
                else:
                    super().__setattr__(name, value)

        w = Wide(5, prec=12)
        self.assertEqual((w.prec, w.extra_seen), (12, 5))
        self.assertEqual(str(w.divide(ONE, THREE)), "0.333333333333")
        self.assertIs(type(w.copy()), Context)
        c = Context(prec=5)
        c.__init__(prec=6)
        self.assertEqual(c.prec, 6)
        self.assertEqual(str(c.divide(ONE, THREE)), "0.333333")

    def test_hot_construction(self):
        total = 0
        for i in range(N):
            c = Context(prec=i % 30 + 1)
            total += c.prec + len(c.flags) + (c.Emax == DefaultContext.Emax)
        self.assertEqual(total, sum(i % 30 + 1 + 9 + 1 for i in range(N)))

    def test_pickle_and_reduce(self):
        c = Context(prec=7, rounding=decimal.ROUND_UP, traps=[Inexact], flags=[Rounded])
        for proto in range(pickle.HIGHEST_PROTOCOL + 1):
            d = pickle.loads(pickle.dumps(c, proto))
            self.assertEqual((d.prec, d.rounding), (7, decimal.ROUND_UP))
            self.assertEqual(dict(d.traps), dict(c.traps))
            self.assertEqual(dict(d.flags), dict(c.flags))


class Stores(KeepContext):
    def test_valid_stores_take_effect_at_once(self):
        c = getcontext()
        seen = []
        for p in (1, 5, 28, 40, 3):
            c.prec = p
            seen.append(str(ONE / THREE))
        self.assertEqual(seen, ["0." + "3" * p for p in (1, 5, 28, 40, 3)])
        c.prec = 2
        c.rounding = decimal.ROUND_UP
        self.assertEqual(str(ONE / THREE), "0.34")
        c.rounding = decimal.ROUND_DOWN
        self.assertEqual(str(Decimal(2) / THREE), "0.66")
        c.capitals = 0
        self.assertEqual(str(Decimal("1E+30") * 10), "1.0e+31")
        c.Emax, c.Emin, c.clamp = 50, -50, 1
        self.assertEqual((c.Emax, c.Emin, c.clamp), (50, -50, 1))

    def test_every_spelling_of_a_store(self):
        c = Context()
        c.prec = 5
        setattr(c, "prec", c.prec + 1)
        Context.__setattr__(c, "prec", c.prec + 1)
        c.__setattr__("prec", c.prec + 1)
        name = "".join(["pr", "ec"])
        setattr(c, name, c.prec + 1)
        self.assertEqual(c.prec, 9)
        self.assertEqual(str(c.divide(ONE, THREE)), "0.333333333")
        total = 0
        for i in range(N):
            setattr(c, "prec", i % 9 + 1)
            total += len(str(c.divide(ONE, THREE)))
        self.assertEqual(total, sum(i % 9 + 3 for i in range(N)))

    def test_errors(self):
        c = Context()
        for name, value, exc in (
            ("prec", 0, ValueError),
            ("prec", "3", TypeError),
            ("prec", 2**70, OverflowError),
            ("Emin", 5, ValueError),
            ("Emax", -5, ValueError),
            ("capitals", 7, ValueError),
            ("clamp", None, TypeError),
            ("rounding", "up", TypeError),
            ("rounding", None, TypeError),
            ("flags", [], TypeError),
            ("traps", {}, KeyError),
            ("precision", 3, AttributeError),
            ("x", 1, AttributeError),
        ):
            with self.assertRaises(exc, msg=(name, value)):
                setattr(c, name, value)
        with self.assertRaises(AttributeError):
            del c.prec
        with self.assertRaises(AttributeError):
            c.nothing = 1
        self.assertEqual(c.prec, DefaultContext.prec)
        hits = 0
        for i in range(600):
            try:
                c.prec = i % 3
            except ValueError:
                hits += 1
        self.assertEqual((hits, c.prec), (200, 2))

    def test_stores_after_the_dictionary_was_seen(self):
        def look(ctx):
            # (Where a context has a `__dict__`, reading it changes how
            # its attributes are laid out.)
            try:
                return vars(ctx)
            except TypeError:
                return None

        c = Context(prec=4)
        look(c)
        self.assertIn("prec=4", repr(c))
        c.prec = 6
        setattr(c, "Emax", 99)
        self.assertEqual((c.prec, c.Emax), (6, 99))
        self.assertIn("prec=6", repr(c))
        self.assertEqual(str(c.divide(ONE, THREE)), "0.333333")
        d = c.copy()
        self.assertEqual((d.prec, d.Emax), (6, 99))
        d.flags[Inexact] = True
        d.clear_flags()
        self.assertFalse(any(d.flags.values()))
        e = Context()
        look(e)
        e.__init__(prec=3)
        self.assertEqual(str(e.divide(ONE, THREE)), "0.333")
        with localcontext(e) as inner:
            look(inner)
            inner.prec = 5
            self.assertEqual(str(ONE / THREE), "0.33333")

    def test_signal_mapping_stores(self):
        c = Context()
        other = Context(flags=[Inexact])
        c.flags = other.flags
        self.assertEqual(dict(c.flags), dict(other.flags))
        self.assertTrue(c.flags[Inexact])
        plain = dict.fromkeys(other.flags, False)
        plain[Overflow] = True
        c.traps = plain
        self.assertIsNot(c.traps, plain)
        self.assertEqual(type(c.traps), type(other.flags))
        self.assertTrue(c.traps[Overflow])
        with self.assertRaises(Overflow):
            c.multiply(Decimal("9E999999"), 10)
        with self.assertRaises(KeyError):
            c.flags = {Inexact: False}
        with self.assertRaises(TypeError):
            c.flags = None


class Copies(KeepContext):
    def test_copy_is_independent(self):
        c = Context(prec=9, rounding=decimal.ROUND_FLOOR, Emin=-9, Emax=9, capitals=0, clamp=1)
        c.flags[Inexact] = True
        c.traps[Clamped] = True
        for d in (c.copy(), c.__copy__(), copy.copy(c)):
            self.assertIs(type(d), Context)
            self.assertEqual(
                (d.prec, d.rounding, d.Emin, d.Emax, d.capitals, d.clamp),
                (9, decimal.ROUND_FLOOR, -9, 9, 0, 1),
            )
            self.assertEqual(dict(d.flags), dict(c.flags))
            self.assertEqual(dict(d.traps), dict(c.traps))
            self.assertIsNot(d.flags, c.flags)
            d.flags[Rounded] = True
            d.traps[Clamped] = False
            d.prec = 3
        self.assertFalse(c.flags[Rounded])
        self.assertTrue(c.traps[Clamped])
        self.assertEqual(c.prec, 9)

    def test_copies_in_a_loop(self):
        c = Context(prec=6)
        total = 0
        for i in range(N):
            d = c.copy()
            d.prec = i % 5 + 1
            total += d.prec + c.prec + len(str(d.divide(ONE, THREE)))
        self.assertEqual(total, sum(2 * (i % 5 + 1) + 6 + 2 for i in range(N)))
        self.assertEqual(c.prec, 6)

    def test_a_mapping_outlives_its_context(self):
        flags = Context().flags
        with self.assertRaises(ValueError):
            flags[Inexact]
        with self.assertRaises(ValueError):
            flags[Inexact] = True
        with self.assertRaises(ValueError):
            len(flags)
        flags = Context().copy().flags
        with self.assertRaises(ValueError):
            flags[Inexact]

    def test_mapping_items(self):
        c = Context()
        f = c.flags
        self.assertIs(f[Inexact], False)
        f[Inexact] = 1
        self.assertIs(f[Inexact], True)
        f[Inexact] = 0
        self.assertIs(f[Inexact], False)
        f[Rounded] = "yes"
        self.assertIs(f[Rounded], True)
        with self.assertRaises(KeyError):
            f[ValueError]
        with self.assertRaises(KeyError):
            f["Inexact"]
        with self.assertRaises(KeyError):
            f[ValueError] = True
        with self.assertRaises(ValueError):
            del f[Inexact]
        raised = 0
        for i in range(N):
            c.clear_flags()
            c.divide(ONE, THREE if i % 2 else ONE)
            raised += f[Inexact] + c.flags[Rounded]
            f[Clamped] = i % 3 == 0
            raised += f[Clamped]
        self.assertEqual(raised, 2 * (N // 2) + (N + 2) // 3)

    def test_clearing(self):
        c = Context(flags=[Inexact, Rounded, Subnormal], traps=[Overflow, Underflow])
        flags, traps = c.flags, c.traps
        c.clear_flags()
        self.assertFalse(any(flags.values()))
        self.assertIs(flags[Inexact], False)
        self.assertTrue(traps[Overflow])
        c.clear_traps()
        self.assertFalse(any(traps.values()))
        self.assertIs(c.flags, flags)
        c.multiply(Decimal("9E999999"), 10)
        self.assertTrue(flags[Overflow])
        for _ in range(500):
            c.divide(ONE, THREE)
            c.clear_flags()
        self.assertFalse(any(flags.values()))

    def test_limits(self):
        c = Context(prec=5, Emin=-20, Emax=30)
        self.assertEqual((c.Etiny(), c.Etop()), (-24, 26))
        c.prec = 9
        self.assertEqual((c.Etiny(), c.Etop()), (-28, 22))
        self.assertIs(type(c.Etiny()), int)


class Current(KeepContext):
    def test_setcontext(self):
        c = Context(prec=6)
        setcontext(c)
        self.assertIs(getcontext(), c)
        self.assertEqual(str(ONE / THREE), "0.333333")
        for template in (DefaultContext, BasicContext, ExtendedContext):
            template.flags[Rounded] = True
            try:
                setcontext(template)
                got = getcontext()
                self.assertIsNot(got, template)
                self.assertEqual(got.prec, template.prec)
                self.assertFalse(any(got.flags.values()))
            finally:
                template.clear_flags()
        for bad in (None, 3, "ctx", Decimal(1)):
            with self.assertRaises(TypeError):
                setcontext(bad)
        with self.assertRaises(TypeError):
            setcontext()

    def test_setcontext_in_a_loop(self):
        a, b = Context(prec=3), Context(prec=7)
        total = 0
        for i in range(N):
            setcontext(a if i % 2 else b)
            total += len(str(ONE / THREE)) + (getcontext() is (a if i % 2 else b))
        self.assertEqual(total, (N // 2) * (5 + 9) + N)

    def test_localcontext(self):
        outer = getcontext()
        outer.prec = 10
        with localcontext() as c:
            self.assertIsNot(c, outer)
            self.assertIs(getcontext(), c)
            c.prec += 2
            self.assertEqual(str(ONE / THREE), "0." + "3" * 12)
            with localcontext(prec=4, rounding=decimal.ROUND_UP) as inner:
                self.assertEqual((inner.prec, inner.rounding), (4, decimal.ROUND_UP))
                self.assertEqual(str(ONE / THREE), "0.3334")
            self.assertIs(getcontext(), c)
        self.assertIs(getcontext(), outer)
        self.assertEqual(str(ONE / THREE), "0." + "3" * 10)
        given = Context(prec=5)
        with localcontext(given) as c:
            self.assertIsNot(c, given)
            self.assertEqual(c.prec, 5)
        with self.assertRaises(TypeError):
            localcontext(precision=3)
        with self.assertRaises(TypeError):
            localcontext(3)
        with self.assertRaises(ValueError):
            localcontext(prec=0)
        try:
            with localcontext() as c:
                c.prec = 2
                raise KeyError("inside")
        except KeyError:
            pass
        self.assertIs(getcontext(), outer)

    def test_localcontext_in_a_loop(self):
        getcontext().prec = 8
        total = 0
        for i in range(N):
            with localcontext() as c:
                c.prec += i % 4
                total += len(str(ONE / THREE))
            total += len(str(ONE / THREE))
            with localcontext(prec=i % 3 + 1):
                total += len(str(ONE / THREE))
        self.assertEqual(total, sum(10 + i % 4 + 10 + i % 3 + 3 for i in range(N)))
        self.assertEqual(getcontext().prec, 8)

    def test_threads_have_their_own(self):
        getcontext().prec = 9
        seen = {}

        def work(p):
            getcontext().prec = p
            for _ in range(200):
                with localcontext() as c:
                    c.prec += 1
            seen[p] = str(ONE / THREE)

        threads = [threading.Thread(target=work, args=(p,)) for p in (3, 5, 12)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(seen, {p: "0." + "3" * p for p in (3, 5, 12)})
        self.assertEqual(getcontext().prec, 9)


class RootsAndFma(KeepContext):
    def test_special_cases(self):
        getcontext().prec = 30
        self.assertEqual(repr(Decimal(2).sqrt()), "Decimal('1.41421356237309504880168872421')")
        self.assertEqual(repr(Decimal("0.25").sqrt()), "Decimal('0.5')")
        self.assertEqual(repr(Decimal("-0").sqrt()), "Decimal('-0')")
        self.assertEqual(repr(Decimal("0E-7").sqrt()), "Decimal('0.0000')")
        self.assertEqual(repr(Decimal("0E+7").sqrt()), "Decimal('0E+3')")
        self.assertEqual(repr(Decimal("1E-7").sqrt()), "Decimal('0.000316227766016837933199889354443')")
        self.assertEqual(repr(Decimal(16).sqrt()), "Decimal('4')")
        self.assertEqual(repr(Decimal("NaN").sqrt()), "Decimal('NaN')")
        self.assertEqual(repr(Decimal("Infinity").sqrt()), "Decimal('Infinity')")
        with self.assertRaises(InvalidOperation):
            Decimal(-1).sqrt()
        self.assertEqual(repr(Decimal(10).fma(3, Decimal("0.5"))), "Decimal('30.5')")
        self.assertEqual(repr(Decimal("Infinity").fma(2, 3)), "Decimal('Infinity')")
        with self.assertRaises(TypeError):
            Decimal(1).fma(1.5, 2)
        with self.assertRaises(InvalidOperation):
            Decimal("Infinity").fma(0, 1)

        class Sub(Decimal):
            pass

        self.assertIs(type(Sub(16).sqrt()), Decimal)
        self.assertEqual(Sub(2).fma(Sub(3), 4), 10)
        c = Context(prec=3)
        self.assertEqual(str(Decimal(2).sqrt(c)), "1.41")
        self.assertEqual(str(Decimal(2).sqrt(context=c)), "1.41")
        self.assertEqual(str(c.sqrt(2)), "1.41")
        self.assertEqual(str(c.fma(2, 3, Decimal("0.004"))), "6.00")
        self.assertTrue(c.flags[Inexact] and c.flags[Rounded])

    def test_against_reference_results(self):
        sigs = [Inexact, Rounded, Subnormal, Underflow, Clamped, Overflow, InvalidOperation]
        state = [12345]

        def rnd():
            state[0] = (state[0] * 6364136223846793005 + 1442695040888963407) & (2**64 - 1)
            return state[0] >> 11

        def value():
            kind = rnd() % 10
            digits = 1 + rnd() % (6 if kind < 4 else 30 if kind < 8 else 70)
            coef = rnd() % (10**digits)
            if kind == 9:
                coef = (rnd() % 2000) ** 2
            exp = int(rnd() % 61) - 30
            if rnd() % 16 == 0:
                exp = int(rnd() % 4001) - 2000
            sign = rnd() % 7 == 0
            return Decimal((int(sign), tuple(int(ch) for ch in str(coef)), exp))

        rounds = [
            decimal.ROUND_HALF_EVEN,
            decimal.ROUND_DOWN,
            decimal.ROUND_UP,
            decimal.ROUND_CEILING,
            decimal.ROUND_FLOOR,
            decimal.ROUND_HALF_UP,
            decimal.ROUND_HALF_DOWN,
            decimal.ROUND_05UP,
        ]
        out = []
        for _ in range(1500):
            prec = [1, 2, 5, 9, 16, 28, 28, 28, 40, 77][rnd() % 10]
            c = Context(
                prec=prec,
                rounding=rounds[rnd() % 8],
                Emin=-[999999, 50, 10][rnd() % 3],
                Emax=[999999, 50, 10][rnd() % 3],
                traps=[],
            )
            x, y, z = value(), value(), value()
            for name, f in (
                ("sqrt", lambda: x.sqrt(c)),
                ("csqrt", lambda: c.sqrt(x)),
                ("fma", lambda: x.fma(y, z, c)),
                ("cfma", lambda: c.fma(x, y, z)),
                ("fmai", lambda: x.fma(3, -7, context=c)),
            ):
                c.clear_flags()
                r = repr(f())
                flags = "".join("1" if c.flags[s] else "0" for s in sigs)
                out.append("%s %s %s %s %s -> %s %s" % (name, prec, x, y, z, r, flags))
            out.append("%d %d" % (c.Etiny(), c.Etop()))
        digest = hashlib.sha256("\n".join(out).encode()).hexdigest()
        self.assertEqual(len(out), 9000)
        self.assertEqual(digest, "5c4223afe855a532fbd575882a6d41a81c2b4d2b592cc3f96f573fd4dfa838fe")


class PlainSetattr(unittest.TestCase):
    def test_setattr_through_hooks_properties_and_slots(self):
        class Hooked:
            def __setattr__(self, name, value):
                object.__setattr__(self, name, (name, value))

        class Prop:
            def __init__(self):
                self._v = 0

            @property
            def v(self):
                return self._v

            @v.setter
            def v(self, value):
                self._v = value * 2

        class Slotted:
            __slots__ = ("a", "b")

        h, p, s = Hooked(), Prop(), Slotted()
        total = 0
        for i in range(N):
            setattr(h, "x", i)
            setattr(p, "v", i)
            setattr(s, "a", i)
            setattr(p, "w", i)
            total += h.x[1] + p.v + s.a + p.w
        self.assertEqual(total, sum(5 * i for i in range(N)))
        self.assertEqual(vars(h), {"x": ("x", N - 1)})
        self.assertEqual(vars(p), {"_v": 2 * (N - 1), "w": N - 1})
        with self.assertRaises(AttributeError):
            setattr(s, "c", 1)
        delattr(p, "w")
        self.assertFalse(hasattr(p, "w"))
        with self.assertRaises(AttributeError):
            delattr(p, "w")
        with self.assertRaises(TypeError):
            setattr(p, 3, 1)

    def test_names_with_lone_surrogates(self):
        class Bag:
            pass

        b = Bag()
        name = "x\udc80"
        setattr(b, name, 5)
        self.assertEqual(getattr(b, name), 5)
        self.assertTrue(hasattr(b, name))
        b.plain = 1
        self.assertEqual(b.plain, 1)
        delattr(b, name)
        self.assertFalse(hasattr(b, name))


if __name__ == "__main__":
    unittest.main()
