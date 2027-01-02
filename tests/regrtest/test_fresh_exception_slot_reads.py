"""Pseudo-slot reads of fresh exception instances (`ValueError(...).args`)
whose receiver the read releases, and of classes that change how the name
resolves."""

import gc
import unittest


class Fin(Exception):
    log = []

    def __del__(self):
        Fin.log.append("del")


class Shadow(Exception):
    @property
    def args(self):
        return ("shadowed",)


class Hooked(Exception):
    def __getattribute__(self, name):
        if name == "args":
            return ("hooked",)
        return super().__getattribute__(name)


class FreshExceptionSlotTest(unittest.TestCase):
    def test_args_of_temporaries(self):
        for i in range(300):
            self.assertEqual(ValueError("abc", i).args, ("abc", i))
            self.assertEqual(KeyError(i).args, (i,))
            self.assertIsNone(ValueError().__traceback__)
            self.assertIsNone(ValueError().__cause__)
            self.assertFalse(ValueError().__suppress_context__)

    def test_finalizer_runs_after_read(self):
        Fin.log.clear()
        for _ in range(300):
            a = Fin(1).args
            Fin.log.append(a[0])
        gc.collect()
        self.assertEqual(Fin.log, ["del", 1] * 300)

    def test_shadowing_classes(self):
        def read(e):
            return e.args

        for _ in range(100):
            self.assertEqual(read(ValueError(1)), (1,))
            self.assertEqual(read(Shadow(1)), ("shadowed",))
            self.assertEqual(read(Hooked(1)), ("hooked",))
        for _ in range(100):
            self.assertEqual(Shadow(2).args, ("shadowed",))
            self.assertEqual(Hooked(2).args, ("hooked",))

    def test_class_changes_between_reads(self):
        class E(Exception):
            pass

        for i in range(300):
            if i == 150:
                E.args = property(lambda self: "late")
            got = E(i).args
            self.assertEqual(got, "late" if i >= 150 else (i,))

    def test_args_assignment(self):
        for i in range(300):
            e = ValueError(i)
            e.args = (i, i)
            self.assertEqual(e.args, (i, i))


if __name__ == "__main__":
    unittest.main()
