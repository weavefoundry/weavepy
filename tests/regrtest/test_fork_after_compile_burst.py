"""A fork at any point after a burst of background compiles (while the
JIT's worker is still waiting for more work, just as it gives up waiting,
and after it has gone idle) leaves a parent and a child that both go on
compiling and running code with the right results, and no warning about
forking a multi-threaded process."""

import os
import sys
import time
import warnings


def make(k):
    # Distinct code objects, so each compiles on its own.
    src = f"""
def f{k}(n):
    acc = []
    total = 0
    for i in range(n):
        total += (i * {k}) % 11
        if i % 7 == 0:
            acc.append(total)
    return total, len(acc), acc[-1]
"""
    ns = {}
    exec(src, ns)
    return ns[f"f{k}"]


def expected(k, n):
    acc = []
    total = 0
    for i in range(n):
        total += (i * k) % 11
        if i % 7 == 0:
            acc.append(total)
    return total, len(acc), acc[-1]


def warm(funcs, base, reps, n):
    for _ in range(reps):
        for k, f in enumerate(funcs, base):
            assert f(n) == expected(k, n), k


if hasattr(os, "fork") and sys.platform != "win32":
    # Delays around the worker's wait for more work, in seconds.
    delays = [0.0, 0.001, 0.005, 0.012, 0.018, 0.020, 0.022, 0.030, 0.060]
    base = 1000
    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        for round_no, delay in enumerate(delays * 2):
            base += 100
            funcs = [make(k) for k in range(base, base + 8)]
            warm(funcs, base, 60, 40)
            time.sleep(delay)
            pid = os.fork()
            if pid == 0:
                ok = True
                try:
                    warm(funcs, base, 20, 120)
                    fresh = [make(k) for k in range(base + 50, base + 56)]
                    warm(fresh, base + 50, 80, 60)
                except BaseException:
                    ok = False
                os._exit(0 if ok else 1)
            # The parent compiles too while the child runs.
            more = [make(k) for k in range(base + 70, base + 74)]
            warm(more, base + 70, 60, 40)
            _, status = os.waitpid(pid, 0)
            assert os.waitstatus_to_exitcode(status) == 0, (round_no, status)
            warm(funcs, base, 5, 120)
    threaded = [w for w in caught if "multi-threaded" in str(w.message)]
    assert not threaded, [str(w.message) for w in threaded]
print("ok")
