"""Standard output asked to flush each line, by a program that then dies."""

import subprocess
import sys
import unittest


def output_of(body):
    code = "import io, os, sys\n%s\nos._exit(3)\n" % body
    done = subprocess.run([sys.executable, "-c", code], stdout=subprocess.PIPE)
    assert done.returncode == 3, done
    return done.stdout.replace(b"\r\n", b"\n")


LINES = "sys.stdout.reconfigure(line_buffering=True)\n"


class StdoutLineBuffering(unittest.TestCase):
    def test_held_by_default(self):
        self.assertEqual(output_of("print('one')"), b"")
        self.assertEqual(output_of("print('one', flush=True); print('two')"),
                         b"one\n")

    def test_print(self):
        self.assertEqual(output_of(LINES + "print('one'); print(2, 3)"),
                         b"one\n2 3\n")
        self.assertEqual(output_of(LINES + "print('one'); print('two', end='')"),
                         b"one\n")

    def test_write(self):
        self.assertEqual(
            output_of(LINES + "sys.stdout.write('one\\ntwo'); sys.stdout.write('three')"),
            b"one\ntwo")

    def test_in_a_loop(self):
        body = LINES + ("def f(n):\n"
                        "    for i in range(n): print(i)\n"
                        "f(3000)")
        self.assertEqual(output_of(body).split(),
                         [b"%d" % i for i in range(3000)])

    def test_turned_off_again(self):
        self.assertEqual(
            output_of(LINES + "print('one')\n"
                      "sys.stdout.reconfigure(line_buffering=False)\n"
                      "print('two')"),
            b"one\n")

    def test_turning_it_on_flushes(self):
        self.assertEqual(output_of("print('one')\n" + LINES + "print(2, end='')"),
                         b"one\n")

    def test_wrapper_of_ones_own(self):
        self.assertEqual(
            output_of("out = io.TextIOWrapper(sys.stdout.buffer, "
                      "line_buffering=True)\n"
                      "sys.stdout = out\n"
                      "print('one'); print('two', end='')"),
            b"one\n")


if __name__ == "__main__":
    unittest.main()
