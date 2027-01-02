"""subprocess.run with a timeout doesn't wait for what the killed command
started, which may hold the pipes of its output open for longer."""

import subprocess
import sys
import time
import unittest

SLOW = 12


@unittest.skipIf(sys.platform == "win32", "runs a POSIX shell")
class RunTimeoutTests(unittest.TestCase):
    def expire(self, command, **kwargs):
        start = time.monotonic()
        with self.assertRaises(subprocess.TimeoutExpired) as caught:
            subprocess.run(command, shell=True, **kwargs)
        self.assertLess(time.monotonic() - start, SLOW - 2)
        return caught.exception

    def test_captured_output(self):
        # (The shell starts a process for sleep: another command follows.)
        self.expire("sleep %d; true" % SLOW, timeout=0.1, capture_output=True)

    def test_output_so_far(self):
        exc = self.expire(
            "echo so far; sleep %d; true" % SLOW, timeout=2, capture_output=True
        )
        self.assertEqual(exc.stdout, b"so far\n")
        self.assertEqual(exc.timeout, 2)

    def test_input(self):
        self.expire(
            "cat; sleep %d; true" % SLOW, input=b"x", timeout=0.1, capture_output=True
        )

    def test_in_time(self):
        done = subprocess.run("echo done", shell=True, timeout=60, capture_output=True)
        self.assertEqual((done.returncode, done.stdout, done.stderr), (0, b"done\n", b""))


if __name__ == "__main__":
    unittest.main()
