"""Exceptions caught by a named clause, let through by handlers that don't
take them, and raised again or replaced inside a handler, in code warm
enough to be compiled: what the clause binds, the context and cause, the
traceback's lines, the handled exception afterwards, and the name a clause
binds unbound again.
"""

import gc
import sys
import traceback
import unittest

ROUNDS = 400


def lines(exc):
    """The traceback as (function, line within it)."""
    out = []
    tb = exc.__traceback__
    while tb is not None:
        code = tb.tb_frame.f_code
        out.append((code.co_name, tb.tb_lineno - code.co_firstlineno))
        tb = tb.tb_next
    return out


def chain(exc):
    """The exception's class, its cause's and its context's."""
    def name(e):
        return None if e is None else type(e).__name__
    return (name(exc), name(exc.__cause__), name(exc.__context__),
            exc.__suppress_context__)


class Custom(Exception):
    def __init__(self, code, text="?"):
        super().__init__(code, text)
        self.code = code


class Other(Custom):
    pass


def throw(kind, value):
    raise kind(value)


def second(kind, i):
    try:
        raise kind(i)
    except KeyError:
        return "key"
    except (TypeError, IndexError) as e:
        return ("pair", type(e).__name__, e.args)
    except Custom as e:
        return ("custom", e.code, lines(e))
    except ValueError as e:
        return ("value", e.args, lines(e))


def missed(kind, i):
    try:
        try:
            raise kind(i)
        except KeyError as e:
            return "inner", e.args
        except IndexError:
            return "index"
    except ValueError as e:
        return "outer", e.args, lines(e), chain(e)
    except Custom as e:
        return "custom", e.code, lines(e), chain(e)


def missed_out(kind, i):
    try:
        throw(kind, i)
    except KeyError as e:
        return "inner", e.args


def bare_again(i):
    try:
        try:
            raise ValueError(i)
        except ValueError:
            raise
    except ValueError as e:
        return e.args, lines(e), chain(e)


def named_again(i):
    try:
        try:
            raise ValueError(i)
        except ValueError as e:
            raise e
    except ValueError as f:
        return f.args, lines(f), chain(f), "e" in locals()


def replaced(i):
    try:
        try:
            raise ValueError(i)
        except ValueError as e:
            raise KeyError(i) from e
    except KeyError as f:
        return (f.args, lines(f), chain(f), lines(f.__cause__),
                "e" in locals())


def replaced_plain(i):
    try:
        try:
            raise ValueError(i)
        except ValueError:
            raise KeyError(i)
    except KeyError as f:
        return f.args, lines(f), chain(f), lines(f.__context__)


def replaced_none(i):
    try:
        try:
            throw(ValueError, i)
        except ValueError as e:
            raise KeyError(i) from None
    except KeyError as f:
        return f.args, lines(f), chain(f), lines(f.__context__)


def raise_out(i):
    try:
        throw(ValueError, i)
    except ValueError as e:
        raise KeyError(i) from e


def through_finally(i, log):
    try:
        try:
            raise ValueError(i)
        finally:
            log.append(type(sys.exception()).__name__)
    except ValueError as e:
        return e.args, lines(e), chain(e)


def three_deep(i):
    try:
        try:
            try:
                raise Other(i)
            except KeyError:
                return "key"
        except (IndexError, ValueError) as e:
            return "pair", e
    except Custom as e:
        return type(e).__name__, e.code, lines(e)


def handled_after(i):
    seen = []
    try:
        raise ValueError(i)
    except ValueError as e:
        seen.append(sys.exception() is e)
        try:
            raise KeyError(i)
        except KeyError as f:
            seen.append(sys.exception() is f)
            seen.append(f.__context__ is e)
        seen.append(sys.exception() is e)
        try:
            try:
                raise KeyError(i)
            except IndexError:
                pass
        except KeyError as f:
            seen.append(f.__context__ is e)
        seen.append(sys.exception() is e)
    seen.append(sys.exception() is None)
    return seen


def unbound_after(i):
    try:
        raise ValueError(i)
    except ValueError as e:
        pass
    try:
        return e
    except UnboundLocalError as f:
        return str(f)


def in_loop(items):
    """The iterator below the handlers stays in place."""
    out = []
    for a in items:
        for b in (1, 2):
            try:
                try:
                    if a % 2:
                        raise ValueError(a, b)
                    raise KeyError(a, b)
                except ValueError as e:
                    raise IndexError(*e.args) from e
            except (KeyError, IndexError) as e:
                out.append((type(e).__name__, e.args))
    return out


def with_operands(i):
    """Values under the raise on the stack are dropped."""
    def fail():
        raise ValueError(i)
    try:
        try:
            return [i, i + 1, fail()]
        except KeyError:
            return None
    except ValueError as e:
        return e.args, lines(e)


def generator(n):
    for i in range(n):
        try:
            try:
                raise ValueError(i)
            except KeyError:
                yield "key"
        except ValueError as e:
            yield e.args, lines(e), sys.exception() is e


class Again(unittest.TestCase):
    def every_time(self, want, f, *args):
        for _ in range(ROUNDS):
            got = f(*args)
            if got != want:
                self.assertEqual(got, want)

    def test_second_clause(self):
        self.every_time("key", second, KeyError, 1)
        self.every_time(("pair", "IndexError", (3,)), second, IndexError, 3)
        self.every_time(("pair", "TypeError", (3,)), second, TypeError, 3)
        self.every_time(("value", (4,), [("second", 2)]),
                        second, ValueError, 4)
        self.every_time(("custom", 5, [("second", 2)]), second, Custom, 5)
        self.every_time(("custom", 6, [("second", 2)]), second, Other, 6)
        try:
            second(OSError, 7)
        except OSError as e:
            self.assertEqual(lines(e)[1:], [("second", 2)])
        else:
            self.fail("not raised")

    def test_missed_inside(self):
        self.every_time(("inner", (1,)), missed, KeyError, 1)
        self.every_time("index", missed, IndexError, 1)
        self.every_time(("outer", (2,), [("missed", 3)],
                         ("ValueError", None, None, False)),
                        missed, ValueError, 2)
        self.every_time(("custom", 3, [("missed", 3)],
                         ("Other", None, None, False)), missed, Other, 3)

    def test_missed_and_out(self):
        self.every_time(("inner", (1,)), missed_out, KeyError, 1)

        def run(i):
            try:
                missed_out(ValueError, i)
            except ValueError as e:
                return e.args, lines(e)
        self.every_time(((9,), [("run", 2), ("missed_out", 2),
                                ("throw", 1)]), run, 9)

    def test_raised_again(self):
        self.every_time(((1,), [("bare_again", 3)],
                         ("ValueError", None, None, False)), bare_again, 1)
        self.every_time(((2,), [("named_again", 5), ("named_again", 3)],
                         ("ValueError", None, None, False), False),
                        named_again, 2)

    def test_replaced(self):
        self.every_time(((1,), [("replaced", 5)],
                         ("KeyError", "ValueError", "ValueError", True),
                         [("replaced", 3)], False), replaced, 1)
        self.every_time(((2,), [("replaced_plain", 5)],
                         ("KeyError", None, "ValueError", False),
                         [("replaced_plain", 3)]), replaced_plain, 2)
        self.every_time(((3,), [("replaced_none", 5)],
                         ("KeyError", None, "ValueError", True),
                         [("replaced_none", 3), ("throw", 1)]),
                        replaced_none, 3)

    def test_replaced_and_out(self):
        def run(i):
            try:
                raise_out(i)
            except KeyError as e:
                return (e.args, lines(e), chain(e), lines(e.__cause__),
                        sys.exception() is e)
        self.every_time(((4,), [("run", 2), ("raise_out", 4)],
                         ("KeyError", "ValueError", "ValueError", True),
                         [("raise_out", 2), ("throw", 1)], True), run, 4)
        self.assertIsNone(sys.exception())

    def test_finally(self):
        log = []
        self.every_time(((1,), [("through_finally", 3)],
                         ("ValueError", None, None, False)),
                        through_finally, 1, log)
        self.assertEqual(log, ["ValueError"] * ROUNDS)

    def test_three_deep(self):
        self.every_time(("Other", 8, [("three_deep", 4)]), three_deep, 8)

    def test_handled_exception(self):
        self.every_time([True] * 7, handled_after, 1)

    def test_name_unbound(self):
        self.every_time("cannot access local variable 'e' where it is not "
                        "associated with a value", unbound_after, 1)

    def test_loop(self):
        want = []
        for a in range(6):
            for b in (1, 2):
                want.append(("IndexError" if a % 2 else "KeyError", (a, b)))
        self.every_time(want, in_loop, range(6))

    def test_operands(self):
        self.every_time(((3,), [("with_operands", 6), ("fail", 1)]),
                        with_operands, 3)

    def test_generator(self):
        for i, got in enumerate(generator(ROUNDS)):
            self.assertEqual(got, ((i,), [("generator", 4)], True))
        self.assertIsNone(sys.exception())

    def test_same_instance(self):
        """One exception raised again and again grows its traceback."""
        def run(e, n):
            for _ in range(n):
                try:
                    raise e
                except ValueError as f:
                    if f is not e:
                        return "another"
            return len(lines(e))
        self.assertEqual(run(ValueError(1), ROUNDS), ROUNDS)

    def test_context_kept(self):
        """A context the exception already has stays."""
        def run(i):
            e = ValueError(i)
            e.__context__ = OSError(i)
            try:
                raise e
            except ValueError as f:
                return chain(f)
        self.every_time(("ValueError", None, "OSError", False), run, 1)

    def test_clause_changes(self):
        """What a clause names is looked up at each raise."""
        space = {}
        exec("class A(Exception): pass\n"
             "class B(Exception): pass\n"
             "Named = A\n"
             "def run(kind):\n"
             "    try:\n"
             "        try:\n"
             "            raise kind(1)\n"
             "        except Named as e:\n"
             "            return 'inner'\n"
             "    except Exception as e:\n"
             "        return 'outer'\n", space)
        run, a, b = space["run"], space["A"], space["B"]
        for _ in range(ROUNDS):
            self.assertEqual((run(a), run(b)), ("inner", "outer"))
        space["Named"] = b
        self.assertEqual((run(a), run(b)), ("outer", "inner"))
        space["Named"] = (a, b)
        self.assertEqual((run(a), run(b)), ("inner", "inner"))
        space["Named"] = 5
        with self.assertRaises(TypeError):
            try:
                raise a(1)
            except space["Named"]:
                pass
        self.assertEqual(run(a), "outer")
        del space["Named"]
        self.assertEqual(run(a), "outer")

    def test_not_a_class(self):
        def run(what, i):
            try:
                try:
                    raise ValueError(i)
                except what as e:
                    return "caught", e.args
            except TypeError as e:
                return "refused", chain(e)
        for _ in range(ROUNDS):
            self.assertEqual(run(ValueError, 1), ("caught", (1,)))
        self.assertEqual(run(int, 1),
                         ("refused", ("TypeError", None, "ValueError",
                                      False)))

    def test_locals_let_go(self):
        """A clause's cleanup lets its exception, and its frames, go."""
        alive = []

        class Held:
            def __init__(self):
                alive.append(1)

            def __del__(self):
                alive.pop()

        def inner(i):
            held = Held()
            raise ValueError(i)

        def run(i):
            try:
                try:
                    inner(i)
                except ValueError as e:
                    raise KeyError(i) from e
            except KeyError as f:
                return len(alive), f.args
        for i in range(ROUNDS):
            self.assertEqual(run(i), (1, (i,)))
            gc.collect(0)
            self.assertEqual(len(alive), 0)

    def test_traceback_text(self):
        def run(i):
            try:
                replaced_out(i)
            except KeyError as e:
                return traceback.format_exception(e)

        def replaced_out(i):
            try:
                raise ValueError(i)
            except ValueError as e:
                raise KeyError(i) from e
        first = run(1)
        self.assertIn("direct cause", "".join(first))
        self.every_time(first, run, 1)

    def test_frame_line(self):
        """The frame's own line while a handler runs."""
        def run(i):
            here = sys._getframe()
            start = here.f_code.co_firstlineno
            out = []
            try:
                try:
                    raise ValueError(i)
                except KeyError:
                    pass
            except ValueError as e:
                out.append(here.f_lineno - start)
                out.append(e.__traceback__.tb_frame is here)
                out.append(e.__traceback__.tb_lineno - start)
            return out
        self.every_time([10, True, 6], run, 1)


if __name__ == "__main__":
    unittest.main()
