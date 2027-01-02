"""Errors a warm loop raises without leaving compiled code: a built-in
method's (`str.index`, `list.pop`, `dict.pop`, ...) on a local or a stack
receiver, a number operator's (a zero divisor, a negative shift count, zero
to a negative power), `len()` of an object without a length, `next()` at
the end of a plain iterator and a failing `assert`. Each keeps the type,
arguments, message, traceback and context the full call gives it, releases
its temporaries before the handler runs, and reaches a caller's handler or
a `finally` on the way. `str(e)` and `format(e)` of an exception follow
the class's own `__str__` and `__format__` as they come and go."""

import sys
import unittest

N = 3000


def trace(e):
    out = []
    tb = e.__traceback__
    while tb is not None:
        code = tb.tb_frame.f_code
        out.append((code.co_name, tb.tb_lineno - code.co_firstlineno))
        tb = tb.tb_next
    return out


def loop(fn, *args):
    last = None
    count = 0
    for i in range(N):
        try:
            fn(*args)
        except Exception as e:
            count += 1
            last = e
    return count, last


def m_index(s, x):
    return s.index(x)


def m_rindex(s, x):
    return s.rindex(x)


def m_find(s, x):
    return s.find(x)


def m_rfind(s, x):
    return s.rfind(x)


def m_count(s, x):
    return s.count(x)


def m_strip(s, x):
    return s.strip(x)


def m_lstrip(s, x):
    return s.lstrip(x)


def m_rstrip(s, x):
    return s.rstrip(x)


def m_list_remove(xs, x):
    xs.remove(x)


def m_list_index(xs, x):
    return xs.index(x)


def m_pop(xs):
    return xs.pop()


def m_pop_key(d, k):
    return d.pop(k)


def m_set_remove(s, k):
    s.remove(k)


def m_split(s, sep):
    return s.split(sep)


def m_join(s, xs):
    return s.join(xs)


def m_startswith(s, p):
    return s.startswith(p)


def m_replace(s, a, b):
    return s.replace(a, b)


def m_format(s, a):
    return s.format(a)


def m_get(d, k):
    return d.get(k)


def m_encode(s):
    return s.encode("ascii")


class Box:
    def __init__(self):
        self.s = "abc"
        self.xs = [1, 2, 3]
        self.d = {"a": 1}
        self.e = []


def st_index(b):
    return b.s.index("z")


def st_const():
    return "abc".index("z")


def st_remove(b):
    b.xs.remove(9)


def st_pop(b):
    return b.e.pop()


def st_pop_key(b):
    return b.d.pop("zz")


def st_fresh_list():
    return [].pop()


def st_fresh_dict():
    return {}.pop("k")


def st_nested(b):
    return b.s.upper().index("z")


class BuiltinMethodErrors(unittest.TestCase):
    def check(self, fn, args, kind, eargs, text=None):
        count, e = loop(fn, *args)
        self.assertEqual(count, N)
        self.assertIs(type(e), kind)
        self.assertEqual(e.args, eargs)
        if text is None:
            text = eargs[0]
        self.assertEqual(str(e), text)
        self.assertEqual(trace(e), [("loop", 5), (fn.__name__, 1)])
        self.assertIsNone(e.__context__)
        self.assertIsNone(e.__cause__)

    def test_local_receivers(self):
        self.check(m_index, ("abc", "z"), ValueError, ("substring not found",))
        self.check(m_rindex, ("abc", "z"), ValueError, ("substring not found",))
        self.check(m_list_remove, ([1, 2, 3], 9), ValueError, ("list.remove(x): x not in list",))
        self.check(m_list_index, ([1, 2, 3], 9), ValueError, ("list.index(x): x not in list",))
        self.check(m_pop, ([],), IndexError, ("pop from empty list",))
        self.check(m_pop_key, ({"a": 1}, "zz"), KeyError, ("zz",), "'zz'")
        self.check(m_set_remove, ({1, 2}, 9), KeyError, (9,), "9")
        self.check(m_pop, (set(),), KeyError, ("pop from an empty set",), "'pop from an empty set'")
        self.check(m_split, ("a,b", ""), ValueError, ("empty separator",))
        self.check(
            m_join, (",", [1, 2]), TypeError, ("sequence item 0: expected str instance, int found",)
        )
        self.check(
            m_format,
            ("{} {}", 1),
            IndexError,
            ("Replacement index 1 out of range for positional args tuple",),
        )
        self.check(
            m_encode,
            ("caf\xe9",),
            UnicodeEncodeError,
            ("ascii", "caf\xe9", 3, 4, "ordinal not in range(128)"),
            "'ascii' codec can't encode character '\\xe9' in position 3: ordinal not in range(128)",
        )

    def test_argument_errors(self):
        for fn, name in ((m_index, "index"), (m_rindex, "rindex"), (m_find, "find"), (m_rfind, "rfind"), (m_count, "count")):
            with self.subTest(name):
                self.check(fn, ("abc", 5), TypeError, (name + "() argument 1 must be str, not int",))
                self.check(fn, ("abc", None), TypeError, (name + "() argument 1 must be str, not None",))
        self.check(m_strip, ("abc", 5), TypeError, ("strip arg must be None or str",))
        self.check(m_lstrip, ("abc", 5), TypeError, ("lstrip arg must be None or str",))
        self.check(m_rstrip, ("abc", 5), TypeError, ("rstrip arg must be None or str",))
        self.check(
            m_startswith,
            ("abc", 5),
            TypeError,
            ("startswith first arg must be str or a tuple of str, not int",),
        )
        self.check(
            m_replace, ("abc", "a", 5), TypeError, ("replace() argument 2 must be str, not int",)
        )
        self.check(
            m_get,
            ({}, []),
            TypeError,
            ("cannot use 'list' as a dict key (unhashable type: 'list')",),
        )

    def test_stack_receivers(self):
        b = Box()
        self.check(st_index, (b,), ValueError, ("substring not found",))
        self.check(st_const, (), ValueError, ("substring not found",))
        self.check(st_remove, (b,), ValueError, ("list.remove(x): x not in list",))
        self.check(st_pop, (b,), IndexError, ("pop from empty list",))
        self.check(st_pop_key, (b,), KeyError, ("zz",), "'zz'")
        self.check(st_fresh_list, (), IndexError, ("pop from empty list",))
        self.check(st_fresh_dict, (), KeyError, ("k",), "'k'")
        self.check(st_nested, (b,), ValueError, ("substring not found",))
        self.assertEqual((b.s, b.xs, b.d, b.e), ("abc", [1, 2, 3], {"a": 1}, []))

    def test_handler_in_the_loop(self):
        def run(s, x):
            n = 0
            for i in range(N):
                try:
                    s.index(x)
                except ValueError:
                    n += 1
            return n

        self.assertEqual(run("abc", "z"), N)
        self.assertEqual(run("abc", "b"), 0)

    def test_site_that_mostly_succeeds(self):
        out = []
        s = "hello world"
        for i in range(N):
            try:
                out.append(s.index("w" if i % 7 else "?"))
            except ValueError as e:
                out.append(str(e))
        self.assertEqual(out.count("substring not found"), len(range(0, N, 7)))
        self.assertEqual(out.count(6), N - len(range(0, N, 7)))

    def test_temporaries_released_before_the_handler(self):
        log = []

        class Temp:
            def __init__(self, i):
                self.i = i

            def __del__(self):
                log.append(self.i)

        late = None
        for i in range(N):
            try:
                [Temp(i)].index(5)
            except ValueError:
                if len(log) != i + 1 and late is None:
                    late = i
        self.assertIsNone(late)
        self.assertEqual(log, list(range(N)))

    def test_caller_handlers_and_finally(self):
        def no_handler(s):
            return s.index("q") + 1

        def with_finally(s, out):
            try:
                return s.index("q")
            finally:
                out.append(1)

        n = 0
        out = []
        for i in range(N):
            try:
                no_handler("abc")
            except ValueError:
                n += 1
            try:
                with_finally("abc", out)
            except ValueError:
                n += 1
        self.assertEqual((n, len(out)), (2 * N, N))

    def test_context_of_an_error_in_a_handler(self):
        last = None
        for i in range(N):
            try:
                try:
                    "abc".index("z")
                except ValueError:
                    [].pop()
            except IndexError as e:
                last = e
        self.assertIs(type(last.__context__), ValueError)
        self.assertEqual(last.__context__.args, ("substring not found",))
        self.assertEqual(last.args, ("pop from empty list",))


def floordiv(a, b):
    return a // b


def truediv(a, b):
    return a / b


def mod(a, b):
    return a % b


def lshift(a, b):
    return a << b


def rshift(a, b):
    return a >> b


def power(a, b):
    return a**b


def ifloordiv(a, b):
    a //= b
    return a


def itruediv(a, b):
    a /= b
    return a


def imod(a, b):
    a %= b
    return a


def dm(a, b):
    return divmod(a, b)


BIG = int("1" + "0" * 30)


class NumberOperatorErrors(unittest.TestCase):
    def check(self, fn, a, b, kind, message):
        count, e = loop(fn, a, b)
        self.assertEqual(count, N, (fn.__name__, a, b))
        self.assertIs(type(e), kind, (fn.__name__, a, b))
        self.assertEqual(e.args, (message,), (fn.__name__, a, b))
        self.assertEqual(trace(e), [("loop", 5), (fn.__name__, 1)])
        self.assertIsNone(e.__context__)

    def test_zero_divisors(self):
        for fn in (floordiv, truediv, mod, ifloordiv, itruediv, imod, dm):
            for a, b in ((1, 0), (1.5, 0), (1, 0.0), (2.5, 0.0), (True, False), (0, 0), (BIG, 0), (1, False)):
                self.check(fn, a, b, ZeroDivisionError, "division by zero")
            self.assertEqual(loop(fn, 7, 2)[0], 0)

    def test_operand_types(self):
        for fn, sym in (
            (floordiv, "//"),
            (truediv, "/"),
            (ifloordiv, "//="),
            (itruediv, "/="),
            (dm, "divmod()"),
        ):
            self.check(
                fn, None, 0, TypeError, "unsupported operand type(s) for %s: 'NoneType' and 'int'" % sym
            )
            self.check(fn, "a", 0, TypeError, "unsupported operand type(s) for %s: 'str' and 'int'" % sym)
        self.check(mod, None, 0, TypeError, "unsupported operand type(s) for %: 'NoneType' and 'int'")
        self.check(mod, "a", 0, TypeError, "not all arguments converted during string formatting")

    def test_shift_counts(self):
        for a, b in ((1, -1), (True, -3), (0, -1), (1 << 70, -1)):
            self.check(lshift, a, b, ValueError, "negative shift count")
            self.check(rshift, a, b, ValueError, "negative shift count")
        self.assertEqual(loop(lshift, 1, 3)[0], 0)
        self.assertEqual(lshift(1, 3), 8)
        self.check(lshift, 1.0, -1, TypeError, "unsupported operand type(s) for <<: 'float' and 'int'")
        self.check(rshift, 1.0, -1, TypeError, "unsupported operand type(s) for >>: 'float' and 'int'")

    def test_zero_to_a_negative_power(self):
        for a, b in ((0, -1), (False, -2), (0.0, -1), (0, -1.5)):
            self.check(power, a, b, ZeroDivisionError, "zero to a negative power")
        self.assertEqual(loop(power, 0, 0)[0], 0)
        self.assertEqual(power(2, -1), 0.5)

    def test_handler_in_the_loop(self):
        n = 0
        t = 0
        msg = None
        for i in range(N):
            try:
                t += 1 // (i % 3)
            except ZeroDivisionError as e:
                n += 1
                msg = str(e)
        self.assertEqual((n, t, msg), (N // 3, N // 3, "division by zero"))

    def test_raised_in_a_callee(self):
        def callee(a, b):
            return a // b

        n = 0
        t = 0
        for i in range(N):
            try:
                t += callee(i, i % 4)
            except ZeroDivisionError:
                n += 1
        self.assertEqual(n, N // 4)
        self.assertEqual(t, sum(i // (i % 4) for i in range(N) if i % 4))

    def test_finally_on_the_way(self):
        out = []
        for i in range(50):
            try:
                try:
                    1 % (i - i)
                finally:
                    out.append(i)
            except ZeroDivisionError as e:
                out.append(str(e))
        self.assertEqual(len(out), 100)
        self.assertEqual(out[-2:], [49, "division by zero"])

    def test_values_below_the_operands(self):
        log = []

        class Temp:
            def __init__(self, i):
                self.i = i

            def __del__(self):
                log.append(self.i)

            def __add__(self, other):
                return other

        n = 0
        late = None
        for i in range(N):
            try:
                x = [i, i + 1][0] + (i + 1) // (i - i)
            except ZeroDivisionError:
                n += 1
            try:
                x = Temp(i) + (i + 1) % (i - i)
            except ZeroDivisionError:
                if len(log) != i + 1 and late is None:
                    late = i
        self.assertEqual(n, N)
        self.assertIsNone(late)
        self.assertEqual(len(log), N)


def length(x):
    return len(x)


def gen():
    yield 1


class NoLen:
    pass


class MetaLen(type):
    def __len__(cls):
        return 7


class WithMeta(metaclass=MetaLen):
    pass


class BadLen:
    def __len__(self):
        return -1


class LenErrors(unittest.TestCase):
    def test_objects_without_a_length(self):
        for name, v in (
            ("int", 5),
            ("int", BIG),
            ("float", 2.5),
            ("bool", True),
            ("NoneType", None),
            ("function", length),
            ("builtin_function_or_method", len),
            ("generator", gen()),
            ("NoLen", NoLen()),
            ("type", NoLen),
            ("module", sys),
            ("complex", 1j),
            ("slice", slice(1)),
        ):
            with self.subTest(name):
                count, e = loop(length, v)
                self.assertEqual(count, N)
                self.assertIs(type(e), TypeError)
                self.assertEqual(e.args, ("object of type '%s' has no len()" % name,))
                self.assertEqual(trace(e), [("loop", 5), ("length", 1)])

    def test_lengths_that_answer(self):
        self.assertEqual(loop(length, [1, 2])[0], 0)
        self.assertEqual(loop(length, WithMeta)[0], 0)
        self.assertEqual((length([1, 2]), length(WithMeta)), (2, 7))
        count, e = loop(length, BadLen())
        self.assertEqual(count, N)
        self.assertIs(type(e), ValueError)
        self.assertEqual(e.args, ("__len__() should return >= 0",))


class NextAtTheEnd(unittest.TestCase):
    def test_plain_iterators(self):
        def makers():
            yield lambda: iter([])
            yield lambda: iter(())
            yield lambda: iter(range(0))
            yield lambda: iter("")
            yield lambda: iter(b"")
            yield lambda: iter({})
            yield lambda: iter(set())

        for make in makers():
            it = make()
            n = 0
            last = None
            for i in range(N):
                try:
                    next(it)
                except StopIteration as e:
                    n += 1
                    last = e
            self.assertEqual(n, N)
            self.assertEqual(last.args, ())
            self.assertIsNone(last.value)
            self.assertEqual(str(last), "")
            self.assertEqual([name for name, _ in trace(last)], ["test_plain_iterators"])

    def test_default_and_items_first(self):
        def run(it):
            out = []
            for i in range(N):
                try:
                    out.append(next(it))
                except StopIteration:
                    out.append("end")
            return out

        out = run(iter([1, 2, 3]))
        self.assertEqual(out[:5], [1, 2, 3, "end", "end"])
        self.assertEqual(out.count("end"), N - 3)
        out = run(iter(range(2)))
        self.assertEqual(out[:4], [0, 1, "end", "end"])
        it = iter("ab")
        got = [next(it, None) for i in range(N)]
        self.assertEqual(got[:4], ["a", "b", None, None])
        self.assertEqual(got.count(None), N - 2)

    def test_list_grown_after_its_iterator_ended(self):
        # An exhausted list iterator stays exhausted.
        xs = [1]
        it = iter(xs)
        seen = []
        for i in range(N):
            try:
                seen.append(next(it))
            except StopIteration:
                if i == 10:
                    xs.append(2)
        self.assertEqual(seen, [1])

    def test_end_in_a_callee(self):
        def take(it):
            return next(it)

        it = iter(())
        count, e = loop(take, it)
        self.assertEqual(count, N)
        self.assertIs(type(e), StopIteration)
        self.assertEqual(trace(e), [("loop", 5), ("take", 1)])


class FailingAssert(unittest.TestCase):
    def test_message_and_bare(self):
        def with_message(x):
            assert x, "bad value"

        def with_object(x):
            assert x, (1, [2])

        def bare(x):
            assert x

        count, e = loop(with_message, 0)
        self.assertEqual(count, N)
        self.assertIs(type(e), AssertionError)
        self.assertEqual(e.args, ("bad value",))
        self.assertEqual(trace(e), [("loop", 5), ("with_message", 1)])
        count, e = loop(with_object, 0)
        self.assertEqual((count, e.args), (N, ((1, [2]),)))
        count, e = loop(bare, 0)
        self.assertEqual((count, e.args, str(e)), (N, (), ""))
        self.assertEqual(loop(with_message, 1)[0], 0)

    def test_handler_in_the_loop(self):
        n = 0
        texts = set()
        for i in range(N):
            try:
                assert i % 2, "even %d" % (i % 4)
            except AssertionError as e:
                n += 1
                texts.add(str(e))
        self.assertEqual(n, N // 2)
        self.assertEqual(sorted(texts), ["even 0", "even 2"])

    def test_assertion_error_rebound(self):
        # The name is read from the builtins at the raise, never the
        # module's own.
        def check(x):
            assert x, "m"

        for _ in range(N):
            try:
                check(0)
            except AssertionError:
                pass
        g = check.__globals__
        g["AssertionError"] = ValueError
        try:
            with self.assertRaises(sys.modules["builtins"].AssertionError):
                check(0)
        finally:
            del g["AssertionError"]


class MyErr(Exception):
    pass


class MyStr(Exception):
    def __str__(self):
        return "custom:" + str(self.args)


class MyFmt(Exception):
    def __format__(self, spec):
        return "fmt"


class MyKey(KeyError):
    pass


class MyRepr(Exception):
    def __repr__(self):
        return "R"


class Arg:
    def __str__(self):
        return "arg-str"

    def __repr__(self):
        return "arg-repr"


class Init(Exception):
    def __init__(self, a, b):
        super().__init__(a)
        self.b = b


def texts(e):
    out = None
    for i in range(N):
        out = (str(e), "%s" % (e,), f"{e}", format(e), f"{e!s}", f"{e!r}")
    return out


class ExceptionText(unittest.TestCase):
    def same(self, e, text, rep):
        self.assertEqual(texts(e), (text, text, text, text, text, rep), rep)

    def test_base_str(self):
        self.same(ValueError("x"), "x", "ValueError('x')")
        self.same(ValueError(), "", "ValueError()")
        self.same(ValueError(1, 2), "(1, 2)", "ValueError(1, 2)")
        self.same(ValueError(5), "5", "ValueError(5)")
        self.same(ValueError(None), "None", "ValueError(None)")
        self.same(ValueError(2.5), "2.5", "ValueError(2.5)")
        self.same(ValueError("x", "y"), "('x', 'y')", "ValueError('x', 'y')")
        self.same(ValueError(b"b"), "b'b'", "ValueError(b'b')")
        self.same(ValueError(Arg()), "arg-str", "ValueError(arg-repr)")
        self.same(ValueError((1, 2)), "(1, 2)", "ValueError((1, 2))")
        self.same(ValueError([1]), "[1]", "ValueError([1])")
        self.same(MyErr("m"), "m", "MyErr('m')")
        self.same(MyErr(), "", "MyErr()")
        self.same(MyRepr("r"), "r", "R")
        self.same(Init("a", "b"), "a", "Init('a')")
        self.same(BaseException("b"), "b", "BaseException('b')")
        self.same(StopIteration(3), "3", "StopIteration(3)")
        self.same(SystemExit(2), "2", "SystemExit(2)")
        self.same(KeyboardInterrupt(), "", "KeyboardInterrupt()")

    def test_key_errors(self):
        self.same(KeyError("k"), "'k'", "KeyError('k')")
        self.same(KeyError(), "", "KeyError()")
        self.same(KeyError(1, 2), "(1, 2)", "KeyError(1, 2)")
        self.same(KeyError(5), "5", "KeyError(5)")
        self.same(KeyError(Arg()), "arg-repr", "KeyError(arg-repr)")
        self.same(MyKey("k"), "'k'", "MyKey('k')")
        self.same(MyKey(), "", "MyKey()")
        self.same(LookupError("l"), "l", "LookupError('l')")
        self.same(IndexError("i"), "i", "IndexError('i')")

    def test_own_str_and_format(self):
        self.assertEqual(
            texts(MyStr("s")),
            ("custom:('s',)", "custom:('s',)", "custom:('s',)", "custom:('s',)", "custom:('s',)", "MyStr('s')"),
        )
        self.assertEqual(texts(MyFmt("f")), ("f", "f", "fmt", "fmt", "f", "MyFmt('f')"))

    def test_kinds_with_their_own_text(self):
        self.same(OSError(5, "failed"), "[Errno 5] failed", "OSError(5, 'failed')")
        self.same(OSError("plain"), "plain", "OSError('plain')")
        self.same(
            FileNotFoundError(2, "nf", "path"),
            "[Errno 2] nf: 'path'",
            "FileNotFoundError(2, 'nf')",
        )
        self.same(
            UnicodeDecodeError("utf-8", b"\xff", 0, 1, "bad"),
            "'utf-8' codec can't decode byte 0xff in position 0: bad",
            "UnicodeDecodeError('utf-8', b'\\xff', 0, 1, 'bad')",
        )
        self.same(
            SyntaxError("msg", ("f.py", 1, 2, "text")),
            "msg (f.py, line 1)",
            "SyntaxError('msg', ('f.py', 1, 2, 'text'))",
        )
        self.same(
            ExceptionGroup("g", [ValueError(1)]),
            "g (1 sub-exception)",
            "ExceptionGroup('g', [ValueError(1)])",
        )
        self.same(AttributeError("a", name="n", obj=1), "a", "AttributeError('a')")
        self.same(ImportError("i", name="mod", path="p"), "i", "ImportError('i')")

    def test_class_gaining_and_losing_its_dunders(self):
        class Shift(Exception):
            pass

        def text(e):
            return str(e), f"{e}"

        e = Shift("s")
        for _ in range(N):
            self.assertEqual(text(e), ("s", "s"))
        Shift.__str__ = lambda self: "one"
        for _ in range(N):
            self.assertEqual(text(e), ("one", "one"))
        Shift.__str__ = lambda self: "two"
        self.assertEqual(text(e), ("two", "two"))
        del Shift.__str__
        self.assertEqual(text(e), ("s", "s"))
        Shift.__format__ = lambda self, spec: "F"
        self.assertEqual(text(e), ("s", "F"))
        del Shift.__format__
        self.assertEqual(text(e), ("s", "s"))
        e.args = ("t", "u")
        self.assertEqual(text(e), ("('t', 'u')", "('t', 'u')"))
        e.args = ()
        self.assertEqual(text(e), ("", ""))

    def test_base_class_gaining_str(self):
        class Base(Exception):
            pass

        class Leaf(Base):
            pass

        class Key(KeyError):
            pass

        e = Leaf("x")
        k = Key("x")
        for _ in range(N):
            self.assertEqual((str(e), str(k)), ("x", "'x'"))
        Base.__str__ = lambda self: "base"
        self.assertEqual(str(e), "base")
        del Base.__str__
        self.assertEqual(str(e), "x")
        Key.__str__ = lambda self: "key"
        self.assertEqual(str(k), "key")
        del Key.__str__
        self.assertEqual(str(k), "'x'")

    def test_text_in_a_handler(self):
        out = set()
        for i in range(N):
            try:
                if i % 3 == 0:
                    raise ValueError("bad %d" % (i % 5))
                elif i % 3 == 1:
                    {}["k%d" % (i % 4)]
                else:
                    int("x%d" % (i % 2))
            except (ValueError, KeyError) as e:
                out.add(str(e))
        self.assertEqual(
            sorted(out),
            [
                "'k0'",
                "'k1'",
                "'k2'",
                "'k3'",
                "bad 0",
                "bad 1",
                "bad 2",
                "bad 3",
                "bad 4",
                "invalid literal for int() with base 10: 'x0'",
                "invalid literal for int() with base 10: 'x1'",
            ],
        )

    def test_args_changed_between_reads(self):
        e = ValueError("a")
        seen = []
        for i in range(50):
            seen.append(str(e))
            e.args = ("a%d" % i,) if i % 2 else ()
        self.assertEqual(seen[:4], ["a", "", "a1", ""])
        self.assertEqual(seen[-1], "")


if __name__ == "__main__":
    unittest.main()
