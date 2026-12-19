"""Threads started one after another each begin with fresh thread state.

WeavePy runs a new Python thread on an OS thread that a finished one
parked, so nothing a thread leaves behind may reach the next one: its
contextvars context, decimal context, running event loop, exception
state, recursion depth or thread-local values. The finished thread's
target must also be released.
"""

import _thread
import asyncio
import contextvars
import decimal
import gc
import os
import subprocess
import sys
import threading
import unittest
import weakref


def run_in_thread(fn, *args):
    out = []

    def body():
        out.append(fn(*args))

    t = threading.Thread(target=body)
    t.start()
    t.join()
    return out[0]


class SequentialThreadState(unittest.TestCase):
    def test_context_var_doesnt_carry_over(self):
        var = contextvars.ContextVar("var", default="unset")

        def setter():
            var.set("set by the first thread")
            return var.get()

        self.assertEqual(run_in_thread(setter), "set by the first thread")
        for _ in range(5):
            self.assertEqual(run_in_thread(var.get), "unset")

    def test_decimal_context_doesnt_carry_over(self):
        default_prec = run_in_thread(lambda: decimal.getcontext().prec)

        def change():
            decimal.getcontext().prec = 5
            return decimal.getcontext().prec

        self.assertEqual(run_in_thread(change), 5)
        for _ in range(5):
            self.assertEqual(
                run_in_thread(lambda: decimal.getcontext().prec), default_prec
            )

    def test_running_loop_doesnt_carry_over(self):
        async def main():
            return asyncio.get_running_loop() is not None

        self.assertTrue(run_in_thread(asyncio.run, main()))
        for _ in range(5):
            self.assertIsNone(run_in_thread(asyncio._get_running_loop))
        self.assertTrue(run_in_thread(asyncio.run, main()))

    def test_exception_state_doesnt_carry_over(self):
        def leave_in_handler():
            try:
                raise KeyError("first")
            except KeyError:
                return sys.exception() is not None

        self.assertTrue(run_in_thread(leave_in_handler))
        for _ in range(5):
            self.assertIsNone(run_in_thread(sys.exception))

    def test_recursion_depth_starts_over(self):
        def deep(n):
            return 0 if n == 0 else 1 + deep(n - 1)

        def overflow():
            def forever():
                return forever()

            try:
                forever()
            except RecursionError:
                return "raised"

        self.assertEqual(run_in_thread(overflow), "raised")
        for _ in range(3):
            self.assertEqual(run_in_thread(deep, 400), 400)

    def test_thread_local_doesnt_carry_over(self):
        local = threading.local()

        def store():
            local.value = threading.get_ident()
            return local.value

        def read():
            return getattr(local, "value", None)

        run_in_thread(store)
        for _ in range(5):
            self.assertIsNone(run_in_thread(read))

    def test_names_are_fresh(self):
        # (CPython reuses idents for threads run one after another.)
        names = set()
        for _ in range(20):
            ident, name = run_in_thread(
                lambda: (threading.get_ident(), threading.current_thread().name)
            )
            self.assertNotEqual(ident, threading.get_ident())
            names.add(name)
        self.assertEqual(len(names), 20)

    def test_finished_target_is_released(self):
        class Target:
            def __call__(self):
                return 1

        target = Target()
        ref = weakref.ref(target)
        t = threading.Thread(target=target)
        t.start()
        t.join()
        del target, t
        gc.collect()
        self.assertIsNone(ref())

    def test_count_returns_to_baseline(self):
        base = _thread._count()
        for _ in range(30):
            t = threading.Thread(target=lambda: None)
            t.start()
            t.join()
        self.assertEqual(_thread._count(), base)

    def test_failed_thread_then_clean_one(self):
        seen = []
        old = threading.excepthook
        threading.excepthook = lambda args: seen.append(args.exc_type)
        try:
            t = threading.Thread(target=lambda: 1 / 0)
            t.start()
            t.join()
        finally:
            threading.excepthook = old
        self.assertEqual(seen, [ZeroDivisionError])
        self.assertEqual(run_in_thread(lambda: 6 * 7), 42)

    def test_overlapping_and_sequential_threads(self):
        # More threads at once than a reuse pool would hold, then more
        # one after another.
        results = []
        lock = threading.Lock()
        gate = threading.Event()

        def work(i):
            gate.wait()
            with lock:
                results.append(i)

        threads = [threading.Thread(target=work, args=(i,)) for i in range(24)]
        for t in threads:
            t.start()
        gate.set()
        for t in threads:
            t.join()
        self.assertEqual(sorted(results), list(range(24)))
        for i in range(24):
            self.assertEqual(run_in_thread(lambda i=i: i * 2), i * 2)

    def test_threads_started_by_threads_finish_before_exit(self):
        code = (
            "import threading, time\n"
            "def child():\n"
            "    time.sleep(0.2)\n"
            "    print('child done', flush=True)\n"
            "def parent():\n"
            "    threading.Thread(target=child).start()\n"
            "t = threading.Thread(target=parent)\n"
            "t.start()\n"
            "t.join()\n"
            "threading.Thread(target=lambda: None).start()\n"
        )
        out = subprocess.run(
            [sys.executable, "-c", code],
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(out.returncode, 0, out.stderr)
        self.assertEqual(out.stdout, "child done\n")

    def _run_script(self, code):
        out = subprocess.run(
            [sys.executable, "-c", code],
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(out.returncode, 0, out.stderr)
        return out.stdout

    @unittest.skipUnless(hasattr(os, "fork"), "needs os.fork")
    def test_fork_child_starting_a_thread_exits(self):
        code = (
            "import os, sys, threading\n"
            "for _ in range(3):\n"
            "    t = threading.Thread(target=lambda: None)\n"
            "    t.start()\n"
            "    t.join()\n"
            "pid = os.fork()\n"
            "if pid:\n"
            "    os.waitpid(pid, 0)\n"
            "    print('parent done', flush=True)\n"
            "    sys.exit(0)\n"
            "main = threading.current_thread()\n"
            "def joiner():\n"
            "    main.join()\n"
            "    print('thread done', flush=True)\n"
            "threading.Thread(target=joiner).start()\n"
            "print('child main done', flush=True)\n"
        )
        out = self._run_script(code)
        self.assertEqual(out, "child main done\nthread done\nparent done\n")

    @unittest.skipUnless(hasattr(os, "fork"), "needs os.fork")
    def test_fork_warning_counts_running_threads_only(self):
        code = (
            "import os, threading, warnings\n"
            "def fork_warns():\n"
            "    with warnings.catch_warnings(record=True) as ws:\n"
            "        warnings.simplefilter('always')\n"
            "        pid = os.fork()\n"
            "        if pid == 0:\n"
            "            os._exit(0)\n"
            "        os.waitpid(pid, 0)\n"
            "    return any('fork' in str(w.message) for w in ws)\n"
            "for _ in range(3):\n"
            "    t = threading.Thread(target=lambda: None)\n"
            "    t.start()\n"
            "    t.join()\n"
            "ready, go = threading.Event(), threading.Event()\n"
            "def work():\n"
            "    ready.set()\n"
            "    go.wait()\n"
            "t = threading.Thread(target=work)\n"
            "t.start()\n"
            "ready.wait()\n"
            "print(fork_warns())\n"
            "go.set()\n"
            "t.join()\n"
            "print(fork_warns())\n"
        )
        self.assertEqual(self._run_script(code), "True\nFalse\n")


if __name__ == "__main__":
    unittest.main()
