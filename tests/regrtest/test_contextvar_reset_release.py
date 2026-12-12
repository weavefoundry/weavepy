"""`ContextVar.set` and `reset` in hot loops release values promptly.

A value that `reset` (or a store over it) lets go dies at once, its
`__del__` running before the next statement, and a weak reference's
callback likewise; set/reset pairs, nested resets, a shared context's copy
on write, and `Context.run` must agree with CPython.
"""

import contextvars
import unittest
import weakref

N = 2000

cv = contextvars.ContextVar("cv", default=0)


class Noisy:
    log = []

    def __init__(self, n):
        self.n = n

    def __del__(self):
        Noisy.log.append(self.n)


class Plain:
    pass


class ContextVarResetReleaseTests(unittest.TestCase):
    def test_set_reset_loop(self):
        def run():
            total = 0
            for i in range(N):
                t = cv.set(i)
                total += cv.get()
                cv.reset(t)
                total += cv.get()
            return total

        self.assertEqual(run(), sum(range(N)))
        self.assertEqual(cv.get(), 0)

    def test_reset_runs_del_promptly(self):
        def run():
            seen = []
            for i in range(N):
                t = cv.set(Noisy(i))
                cv.reset(t)
                seen.append(Noisy.log[-1] if Noisy.log else None)
            return seen

        Noisy.log.clear()
        seen = run()
        self.assertEqual(seen[-3:], [N - 3, N - 2, N - 1])
        self.assertEqual(len(Noisy.log), N)

    def test_overwrite_runs_del_promptly(self):
        def run():
            seen = []
            for i in range(N):
                cv.set(Noisy(i))
                seen.append(len(Noisy.log))
            return seen

        Noisy.log.clear()
        ctx = contextvars.Context()
        seen = ctx.run(run)
        self.assertEqual(seen[:3], [0, 1, 2])
        self.assertEqual(seen[-1], N - 1)

    def test_weakref_callback(self):
        def run():
            hits = []
            for i in range(N):
                p = Plain()
                r = weakref.ref(p, lambda _r: hits.append(1))
                t = cv.set(p)
                del p
                before = len(hits)
                cv.reset(t)
                hits.append(len(hits) - before)
            return hits

        ctx = contextvars.Context()
        hits = ctx.run(run)
        self.assertEqual(hits[-2:], [1, 1])

    def test_copy_on_write(self):
        def run():
            out = None
            for i in range(N):
                t = cv.set(i)
                snap = contextvars.copy_context()
                cv.set(-i)
                out = (snap[cv], cv.get())
                cv.reset(t)
            return out

        ctx = contextvars.Context()
        self.assertEqual(ctx.run(run), (N - 1, -(N - 1)))

    def test_nested_and_errors(self):
        def run():
            errs = []
            for i in range(N):
                t1 = cv.set(1)
                t2 = cv.set(2)
                cv.reset(t2)
                v = cv.get()
                cv.reset(t1)
                try:
                    cv.reset(t1)
                except RuntimeError:
                    errs.append(v)
            return errs[-1], len(errs)

        self.assertEqual(run(), (1, N))


if __name__ == "__main__":
    unittest.main()
