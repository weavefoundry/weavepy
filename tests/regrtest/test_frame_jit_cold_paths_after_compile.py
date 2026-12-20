"""Code compiled while some of its paths had never run gives the same
results once those paths run: a generator whose loop never took a branch,
an `except` clause or a `with` block's error exit before its loop got
hot, and a function whose loop got hot in its first call, so that the
code before the loop had run only once, called again many times."""
import os
import tempfile
import unittest


def numbers(n, flip_at):
    """A generator whose loop takes its `else` path, its `except` clause
    and its `continue` only from `flip_at` on."""
    total = 0
    for i in range(n):
        if i < flip_at:
            total += i
            yield total
        else:
            try:
                if i % 3 == 0:
                    raise KeyError(i)
                total -= 1
            except KeyError as e:
                total += e.args[0] * 2
                continue
            yield -total


def numbers_ref(n, flip_at):
    out = []
    total = 0
    for i in range(n):
        if i < flip_at:
            total += i
            out.append(total)
        else:
            if i % 3 == 0:
                total += i * 2
                continue
            total -= 1
            out.append(-total)
    return out


class Boom(Exception):
    pass


class Guard:
    def __init__(self, log):
        self.log = log

    def __enter__(self):
        self.log.append("in")
        return self

    def __exit__(self, kind, value, tb):
        self.log.append(kind.__name__ if kind else "ok")
        return kind is Boom


def guarded(n, fail_from):
    """A generator whose `with` block raises (and is suppressed) only from
    `fail_from` on."""
    log = []
    for i in range(n):
        with Guard(log):
            if i >= fail_from:
                raise Boom(i)
            yield i
    yield log.count("Boom"), log.count("ok")


def setup_then_loop(n, path):
    """A function whose set-up (a file, a dict, a `try`) runs before its
    one loop."""
    table = {"a": 1, "b": 2}
    with open(path, "w") as f:
        f.write("x" * 10)
    try:
        size = os.path.getsize(path)
    except OSError:
        size = -1
    t = 0
    for i in range(n):
        t += i % 7 + table["a"]
    with open(path) as f:
        text = f.read()
    return t + size + len(text)


def setup_then_loop_ref(n):
    return sum(i % 7 + 1 for i in range(n)) + 10 + 10


class ColdPathTest(unittest.TestCase):
    def test_generator_branch_turns_hot(self):
        for flip in (5000, 3000, 0, 7000):
            self.assertEqual(list(numbers(6000, flip)),
                             numbers_ref(6000, flip))

    def test_generator_with_error_exit_turns_hot(self):
        got = list(guarded(5000, 4000))
        self.assertEqual(got[:-1], list(range(4000)))
        self.assertEqual(got[-1], (1000, 4000))
        got = list(guarded(3000, 3000))
        self.assertEqual(got[-1], (0, 3000))

    def test_prologue_run_again(self):
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "f.txt")
            self.assertEqual(setup_then_loop(20000, path),
                             setup_then_loop_ref(20000))
            for n in [3, 0, 1, 50] * 300:
                self.assertEqual(setup_then_loop(n, path),
                                 setup_then_loop_ref(n))


if __name__ == "__main__":
    unittest.main()
