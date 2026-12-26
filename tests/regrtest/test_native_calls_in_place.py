"""Native functions called from hot code: what each reads of its caller, and
what it changes about the running program, must be what a call from cold
code gives."""

import ast
import functools
import gc
import importlib
import inspect
import signal
import socket
import sys
import time
import unittest
import weakref

N = 3000


def hot(f, *args):
    """`f(*args)` often enough to be compiled; the last result."""
    for _ in range(N):
        r = f(*args)
    return r


class CallerFrame(unittest.TestCase):
    def test_eval_sees_the_callers_locals(self):
        code = compile("a + b", "e", "eval")

        def run(n):
            total = 0
            b = 1
            for a in range(n):
                total += eval(code)
                b = a % 3
            return total

        def slowly(n):
            total = 0
            b = 1
            for a in range(n):
                total += a + b
                b = a % 3
            return total

        self.assertEqual(run(N), slowly(N))

    def test_eval_string_with_locals(self):
        def run(n):
            out = []
            for i in range(n):
                j = -i
                out.append(eval("(i, j)"))
            return out

        self.assertEqual(run(N), [(i, -i) for i in range(N)])

    def test_eval_sees_cells_and_deleted_names(self):
        code = compile("'x' in locals(), y", "e", "eval")

        def run(n):
            y = 0

            def bump():
                nonlocal y
                y += 1

            out = []
            for i in range(n):
                x = i
                if i % 2:
                    del x
                bump()
                out.append(eval(code))
            return out

        self.assertEqual(run(N), [(i % 2 == 0, i + 1) for i in range(N)])

    def test_exec_leaves_the_callers_locals_alone(self):
        code = compile("x = x + 1", "e", "exec")

        def run(n):
            x = 5
            for _ in range(n):
                exec(code)
            return x

        self.assertEqual(run(N), 5)

    def test_each_call_gets_a_snapshot_of_its_own(self):
        def run(n):
            missing = 0
            for i in range(n):
                exec("fresh = 1")
                try:
                    eval("fresh")
                except NameError:
                    missing += 1
                a = eval("locals()")
                a["fresh"] = 2
                b = eval("locals()")
            return missing, a is b, "fresh" in b, b["i"]

        self.assertEqual(run(N), (N, False, False, N - 1))

    def test_exec_binds_in_the_namespaces_given(self):
        code = compile("x = a + 1\ndef f(): return a", "e", "exec")

        def run(n):
            out = []
            for i in range(n):
                g, l = {"a": i}, {}
                exec(code, g, l)
                out.append((l["x"], l["f"](), "x" in g))
            return out

        self.assertEqual(run(N), [(i + 1, i, False) for i in range(N)])

    def test_exec_globals_is_the_callers(self):
        ns = {}
        exec("def run(n):\n"
             "    for i in range(n):\n"
             "        exec('global seen\\nseen = ' + str(i % 7))\n"
             "    return seen\n", ns)
        self.assertEqual(ns["run"](N), (N - 1) % 7)

    def test_compile_inherits_the_callers_future_flags(self):
        plain = "def run(n):\n  for _ in range(n): c = compile('x: undefined_name = 1', 'e', 'exec')\n  return c\n"
        with_future, without = {}, {}
        exec(compile("from __future__ import annotations\n" + plain, "f", "exec"), with_future)
        exec(compile(plain, "f", "exec", dont_inherit=True), without)
        import __future__
        flag = __future__.annotations.compiler_flag
        self.assertTrue(with_future["run"](N).co_flags & flag)
        self.assertFalse(without["run"](N).co_flags & flag)

    def test_frame_readers(self):
        def here(n):
            for _ in range(n):
                f = sys._getframe()
                g = inspect.currentframe()
            return f.f_code.co_name, g is f, f.f_back.f_code.co_name

        self.assertEqual(hot(here, 20), ("here", True, "hot"))

    def test_frame_seen_from_evaluated_code(self):
        code = compile("who(1), who(2)", "e", "eval")

        def who(depth):
            f = sys._getframe(depth)
            return f.f_code.co_name, f.f_lineno

        def caller(n):
            for _ in range(n):
                r = eval(code, {"who": who})
            return r

        first = caller.__code__.co_firstlineno
        self.assertEqual(caller(N), (("<module>", 1), ("caller", first + 2)))

    def test_error_in_evaluated_code(self):
        code = compile("1 // zero", "<expr>", "eval")

        def caller(n):
            seen = set()
            for i in range(n):
                zero = 0
                try:
                    eval(code)
                except ZeroDivisionError as e:
                    tb = e.__traceback__
                    seen.add((tb.tb_frame.f_code.co_name,
                              tb.tb_next.tb_frame.f_code.co_filename,
                              tb.tb_next.tb_next))
            return seen

        self.assertEqual(caller(N), {("caller", "<expr>", None)})

    def test_type_takes_the_callers_module(self):
        ns = {"__name__": "somewhere"}
        exec("def run(n):\n  for _ in range(n): t = type('T', (), {})\n  return t\n", ns)
        self.assertEqual(ns["run"](N).__module__, "somewhere")


class Effects(unittest.TestCase):
    def test_trace_function_installed_in_a_loop(self):
        events = []

        def callee():
            return 1

        def tracer(frame, event, arg):
            if frame.f_code is callee.__code__:
                events.append(event)
            return tracer

        def run(n, at):
            for i in range(n):
                if i == at:
                    sys.settrace(tracer)
                callee()
                if i == at + 1:
                    sys.settrace(None)

        old = sys.gettrace()
        try:
            run(N, -5)
            run(N, N - 10)
        finally:
            sys.settrace(old)
        self.assertEqual(events, ["call", "line", "return"] * 2)

    def test_signal_handler_runs_as_the_call_returns(self):
        got = []
        old = signal.signal(signal.SIGINT, lambda *a: got.append(len(got)))
        try:
            def run(n):
                for i in range(n):
                    signal.raise_signal(signal.SIGINT)
                    if len(got) != i + 1:
                        return i
                return n

            self.assertEqual(run(500), 500)
        finally:
            signal.signal(signal.SIGINT, old)

    def test_reference_counts(self):
        def run(n):
            o = object()
            seen = set()
            for _ in range(n):
                seen.add(sys.getrefcount(o))
            return seen

        cold = run(1)
        self.assertEqual(run(N), cold)

    def test_reference_counts_around_a_failing_call(self):
        def once():
            def func():
                try:
                    raise ValueError
                except ValueError:
                    raise ValueError

            before = sys.getrefcount(func)
            self.assertRaises(ValueError, func)
            self.assertEqual(before, sys.getrefcount(func))
            return before

        self.assertEqual(len({once() for _ in range(300)}), 1)

    def test_clearing_frames_that_are_executing(self):
        class Swallow:
            refused = 0

            def __enter__(self):
                return self

            def __exit__(self, kind, value, tb):
                while tb is not None:
                    try:
                        tb.tb_frame.clear()
                    except RuntimeError:
                        self.refused += 1
                    tb = tb.tb_next
                return True

        def run(manager, args):
            f, *args = args
            kept = [f]
            with manager:
                f(*args)
            return kept, args, f

        def fail(*args):
            raise ValueError(args)

        before = sys.getrefcount(fail)
        for i in range(300):
            manager = Swallow()
            self.assertEqual(run(manager, (fail, i)), ([fail], [i], fail))
            self.assertEqual(manager.refused, 1)
        del manager
        self.assertEqual(sys.getrefcount(fail), before)

    def test_functions_made_take_the_callers_builtins(self):
        space = {"__builtins__": {"type": type, "marker": 7}}
        exec(
            "def f(): return marker\n"
            "def make():\n"
            "    return type(f)(f.__code__, {})\n",
            space,
        )
        for _ in range(300):
            self.assertEqual(space["make"]()(), 7)

    def test_gc_switches(self):
        def run(n):
            out = set()
            for _ in range(n):
                gc.disable()
                a = gc.isenabled()
                gc.enable()
                out.add((a, gc.isenabled(), gc.is_tracked([]), gc.is_tracked(1),
                         len(gc.get_count()), len(gc.get_threshold())))
            return out

        self.assertEqual(run(N), {(False, True, True, False, 3, 3)})

    def test_weak_reference_counts(self):
        class C:
            pass

        def run(n):
            c = C()
            out = set()
            for _ in range(n):
                r = weakref.ref(c)
                out.add((weakref.getweakrefcount(c), weakref.getweakrefs(c) == [r]))
            return out

        self.assertEqual(run(N), {(1, True)})

    def test_errors_from_native_functions(self):
        def run(n):
            seen = set()
            for i in range(n):
                try:
                    socket.htons(-1 if i % 2 else "a")
                except (OverflowError, ValueError) as e:
                    seen.add("range")
                except TypeError as e:
                    seen.add("type")
                try:
                    socket.inet_aton("1.2.3.4.5")
                except OSError:
                    seen.add("os")
            return seen

        self.assertEqual(run(N), {"range", "type", "os"})

    def test_values(self):
        cached = functools.lru_cache(None)(abs)
        cached(-1)

        def run(n):
            for _ in range(n):
                t = time.process_time()
                r = (sys.getdefaultencoding(), socket.ntohs(socket.htons(258)),
                     socket.inet_ntoa(socket.inet_aton("1.2.3.4")),
                     cached.cache_info().currsize, t >= 0)
            return r

        self.assertEqual(run(N), ("utf-8", 258, "1.2.3.4", 1, True))


class ImportedAst(unittest.TestCase):
    def test_tree_from_a_module_importlib_loaded(self):
        # (A module `importlib` loads is an instance of `ModuleType`, which
        # native code may hold in another way than an imported one.)
        saved = sys.modules.pop("ast")
        try:
            fresh = importlib.import_module("ast")
            tree = fresh.parse("f(1, x=[2])")
            self.assertIs(type(tree), fresh.Module)
            self.assertEqual(fresh.dump(tree), ast.dump(ast.parse("f(1, x=[2])")))
            self.assertEqual(fresh.literal_eval("{'a': (1, -2.5)}"), {"a": (1, -2.5)})
        finally:
            sys.modules["ast"] = saved


if __name__ == "__main__":
    unittest.main()
