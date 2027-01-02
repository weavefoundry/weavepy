"""hasattr() and getattr() with a default over a __getattr__ hook that
raises AttributeError from inside an except clause."""

import gc
import sys
import unittest

ROUNDS = 300


class Lazy:
    def __init__(self, d):
        self._d = d

    def __getattr__(self, name):
        try:
            return self._d[name]
        except KeyError:
            raise AttributeError(name)


class Nested:
    def __init__(self, d):
        self._d = d

    def __getattr__(self, name):
        try:
            try:
                return self._d[name]
            except KeyError:
                raise AttributeError(name)
        except ValueError:
            return "value"


class Twice:
    def __getattr__(self, name):
        try:
            raise KeyError(name)
        except KeyError:
            try:
                raise LookupError(name)
            except LookupError:
                raise AttributeError(name)


class Named:
    def __getattr__(self, name):
        try:
            raise KeyError(name)
        except KeyError as e:
            raise AttributeError(name) from e


class Held:
    seen = []

    def __getattr__(self, name):
        try:
            raise KeyError(name)
        except KeyError:
            err = AttributeError(name)
            Held.seen.append(err)
            raise err


class TbKeeper:
    tbs = []
    errs = []

    def __getattr__(self, name):
        try:
            raise KeyError(name)
        except KeyError:
            if name == "tb":
                TbKeeper.tbs.append(sys.exc_info()[2])
            else:
                TbKeeper.errs.append(sys.exception())
            raise AttributeError(name)


class Noisy(KeyError):
    dead = 0

    def __del__(self):
        Noisy.dead += 1


class Finalizing:
    def __getattr__(self, name):
        try:
            raise Noisy(name)
        except KeyError:
            raise AttributeError(name)


class Other:
    def __getattr__(self, name):
        try:
            raise KeyError(name)
        except KeyError:
            raise TypeError(name)


class ProbeTests(unittest.TestCase):
    def test_hits_and_misses(self):
        lz = Lazy({"a": 1})
        t = 0
        for _ in range(ROUNDS):
            t += hasattr(lz, "a") + hasattr(lz, "zz")
            t += getattr(lz, "a", 5) + getattr(lz, "zz", 7)
        self.assertEqual(t, ROUNDS * (1 + 1 + 7))
        with self.assertRaises(AttributeError) as cm:
            lz.zz
        self.assertIsInstance(cm.exception.__context__, KeyError)

    def test_exc_info_restored(self):
        lz = Lazy({})
        for _ in range(ROUNDS):
            self.assertIsNone(sys.exception())
            self.assertFalse(hasattr(lz, "q"))
            self.assertIsNone(sys.exception())
            try:
                raise ValueError("outer")
            except ValueError as outer:
                self.assertFalse(hasattr(lz, "q"))
                self.assertIs(sys.exception(), outer)
                self.assertEqual(getattr(lz, "q", 3), 3)
                self.assertIs(sys.exception(), outer)
            self.assertIsNone(sys.exception())

    def test_nested_clauses(self):
        n, tw, nm = Nested({"b": 2}), Twice(), Named()
        for _ in range(ROUNDS):
            self.assertTrue(hasattr(n, "b"))
            self.assertFalse(hasattr(n, "c"))
            self.assertEqual(getattr(n, "c", 9), 9)
            self.assertFalse(hasattr(tw, "x"))
            self.assertEqual(getattr(tw, "x", 4), 4)
            self.assertFalse(hasattr(nm, "x"))
            self.assertEqual(getattr(nm, "x", 6), 6)
            self.assertIsNone(sys.exception())

    def test_held_error(self):
        h = Held()
        Held.seen.clear()
        for _ in range(ROUNDS):
            self.assertFalse(hasattr(h, "x"))
        self.assertEqual(len(Held.seen), ROUNDS)
        self.assertIsInstance(Held.seen[-1].__context__, KeyError)
        self.assertIsNotNone(Held.seen[-1].__traceback__)
        Held.seen.clear()

    def test_kept_tracebacks(self):
        k = TbKeeper()
        TbKeeper.tbs.clear()
        TbKeeper.errs.clear()
        for _ in range(ROUNDS):
            self.assertFalse(hasattr(k, "tb"))
            self.assertEqual(getattr(k, "err", 1), 1)
        self.assertEqual(len(TbKeeper.tbs), ROUNDS)
        self.assertEqual(len(TbKeeper.errs), ROUNDS)
        for tb in (TbKeeper.tbs[0], TbKeeper.tbs[-1]):
            self.assertEqual(tb.tb_frame.f_code.co_name, "__getattr__")
            self.assertIsNone(tb.tb_next)
        for e in (TbKeeper.errs[0], TbKeeper.errs[-1]):
            self.assertIsInstance(e, KeyError)
            self.assertEqual(e.__traceback__.tb_frame.f_code.co_name, "__getattr__")
        TbKeeper.tbs.clear()
        TbKeeper.errs.clear()

    def test_caught_exception_finalized(self):
        f = Finalizing()
        Noisy.dead = 0
        for i in range(ROUNDS):
            self.assertFalse(hasattr(f, "x"))
            self.assertGreaterEqual(Noisy.dead, i)
        gc.collect()
        self.assertEqual(Noisy.dead, ROUNDS)

    def test_other_errors_propagate(self):
        o = Other()
        for _ in range(ROUNDS):
            with self.assertRaises(TypeError) as cm:
                hasattr(o, "x")
            self.assertIsInstance(cm.exception.__context__, KeyError)
            with self.assertRaises(TypeError):
                getattr(o, "x", None)


if __name__ == "__main__":
    unittest.main()
