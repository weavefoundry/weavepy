"""A value that dies inside a builtin call is finalized before the next
instruction.

A builtin's call can end an object's life: an argument made for the call
alone (`id(D())`, `isinstance(D(), C)`), or a value the call displaces
(`object.__setattr__(h, "held", None)`, `d.pop(k)` discarded). CPython
runs its `__del__` inside the call, so the statement after the call sees
what the finalizer did. Each shape runs from a cold start through every
warm-up stage, and every iteration is checked.
"""

import unittest

N = 3000


class Plain:
    pass


class D:
    log = []

    def __init__(self, n):
        self.n = n

    def __del__(self):
        D.log.append(self.n)


def late(body):
    """The iterations at which `body(i)` left its `D(i)` unfinalized."""
    bad = []
    for i in range(N):
        D.log.clear()
        body(i)
        if D.log != [i]:
            bad.append(i)
    return bad


class PromptFinalizerTests(unittest.TestCase):
    def check(self, loop):
        self.assertEqual(loop(), [])

    def test_object_setattr_displaces(self):
        def loop():
            bad = []
            for i in range(N):
                h = Plain()
                object.__setattr__(h, "held", D(i))
                D.log.clear()
                object.__setattr__(h, "held", None)
                if D.log != [i]:
                    bad.append(i)
            return bad

        self.check(loop)

    def test_object_setattr_after_plain_store(self):
        def loop():
            bad = []
            for i in range(N):
                h = Plain()
                h.held = D(i)
                D.log.clear()
                object.__setattr__(h, "held", None)
                if D.log != [i]:
                    bad.append(i)
            return bad

        self.check(loop)

    def test_object_setattr_real_dictionary(self):
        def loop():
            bad = []
            for i in range(N):
                h = Plain()
                d = h.__dict__
                d["held"] = D(i)
                D.log.clear()
                object.__setattr__(h, "held", None)
                if D.log != [i]:
                    bad.append(i)
            return bad

        self.check(loop)

    def test_setattr_builtin(self):
        def loop():
            bad = []
            for i in range(N):
                h = Plain()
                setattr(h, "held", D(i))
                D.log.clear()
                setattr(h, "held", None)
                if D.log != [i]:
                    bad.append(i)
            return bad

        self.check(loop)

    def test_temporary_argument(self):
        def by_id():
            bad = []
            for i in range(N):
                D.log.clear()
                x = id(D(i))
                if D.log != [i]:
                    bad.append(i)
            return bad

        def by_isinstance():
            bad = []
            for i in range(N):
                D.log.clear()
                x = isinstance(D(i), Plain)
                if D.log != [i]:
                    bad.append(i)
            return bad

        def by_type():
            bad = []
            for i in range(N):
                D.log.clear()
                t = type(D(i))
                if D.log != [i]:
                    bad.append(i)
            return bad

        def by_hash_and_repr():
            bad = []
            for i in range(N):
                D.log.clear()
                x = hash(D(i)) if i % 2 else len(repr(D(i)))
                if D.log != [i]:
                    bad.append(i)
            return bad

        def by_callable_and_bool():
            bad = []
            for i in range(N):
                D.log.clear()
                x = callable(D(i)) if i % 2 else bool(D(i))
                if D.log != [i]:
                    bad.append(i)
            return bad

        for loop in (by_id, by_isinstance, by_type, by_hash_and_repr,
                     by_callable_and_bool):
            with self.subTest(loop=loop.__name__):
                self.check(loop)

    def test_container_methods(self):
        def dict_setitem():
            bad = []
            for i in range(N):
                h = {"k": D(i)}
                D.log.clear()
                h.__setitem__("k", None)
                if D.log != [i]:
                    bad.append(i)
            return bad

        def dict_pop():
            bad = []
            for i in range(N):
                h = {"k": D(i)}
                D.log.clear()
                h.pop("k")
                if D.log != [i]:
                    bad.append(i)
            return bad

        def dict_clear():
            bad = []
            for i in range(N):
                h = {"k": D(i)}
                D.log.clear()
                h.clear()
                if D.log != [i]:
                    bad.append(i)
            return bad

        def list_pop():
            bad = []
            for i in range(N):
                h = [D(i)]
                D.log.clear()
                h.pop()
                if D.log != [i]:
                    bad.append(i)
            return bad

        def list_clear():
            bad = []
            for i in range(N):
                h = [D(i)]
                D.log.clear()
                h.clear()
                if D.log != [i]:
                    bad.append(i)
            return bad

        def set_discard():
            bad = []
            for i in range(N):
                d = D(i)
                h = {d}
                D.log.clear()
                h.discard(d) if i % 2 else h.remove(d)
                del d
                if D.log != [i]:
                    bad.append(i)
            return bad

        for loop in (dict_setitem, dict_pop, dict_clear, list_pop, list_clear,
                     set_discard):
            with self.subTest(loop=loop.__name__):
                self.check(loop)

    def test_result_then_test(self):
        # The call's result decides a branch whose arm reads the log.
        def loop():
            bad = []
            for i in range(N):
                D.log.clear()
                if isinstance(D(i), D):
                    if D.log != [i]:
                        bad.append(i)
                else:
                    bad.append(-1)
            return bad

        self.check(loop)

    def test_finalizer_that_raises_or_resurrects(self):
        kept = []

        class R:
            def __init__(self, n):
                self.n = n

            def __del__(self):
                kept.append(self)
                if self.n % 2:
                    raise ValueError("ignored")

        def loop():
            import io
            import sys

            saved = sys.stderr
            sys.stderr = io.StringIO()
            try:
                bad = []
                for i in range(200):
                    del kept[:]
                    x = id(R(i))
                    if [r.n for r in kept] != [i]:
                        bad.append(i)
                return bad
            finally:
                sys.stderr = saved

        self.check(loop)


if __name__ == "__main__":
    unittest.main()
