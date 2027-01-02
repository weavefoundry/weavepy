"""os.pidfd_open where the platform has it (Linux), with CPython's argument
errors, and asyncio's choice of child watcher that rests on it; a
subprocess run through asyncio either way."""

import asyncio
import os
import sys
import unittest

try:
    from asyncio import unix_events
except ImportError:  # Windows
    unix_events = None


def pidfd_works():
    if not hasattr(os, "pidfd_open"):
        return False
    try:
        os.close(os.pidfd_open(os.getpid()))
    except OSError:
        return False
    return True


@unittest.skipUnless(hasattr(os, "pidfd_open"), "no os.pidfd_open")
class PidfdOpenTests(unittest.TestCase):
    def test_open(self):
        if not pidfd_works():
            self.skipTest("pidfd_open unsupported or blocked")
        fd = os.pidfd_open(os.getpid(), 0)
        try:
            self.assertIsInstance(fd, int)
            self.assertGreaterEqual(fd, 0)
            self.assertFalse(os.get_inheritable(fd))
        finally:
            os.close(fd)
        fd = os.pidfd_open(pid=os.getpid(), flags=os.PIDFD_NONBLOCK)
        os.close(fd)
        self.assertEqual(os.PIDFD_NONBLOCK, os.O_NONBLOCK)

    def test_errors(self):
        with self.assertRaises(OSError):
            os.pidfd_open(-1)
        with self.assertRaisesRegex(
            TypeError, r"pidfd_open\(\) missing required argument 'pid' \(pos 1\)"
        ):
            os.pidfd_open()
        with self.assertRaisesRegex(
            TypeError, r"pidfd_open\(\) takes at most 2 arguments \(3 given\)"
        ):
            os.pidfd_open(1, 0, 1)
        with self.assertRaisesRegex(
            TypeError, "'str' object cannot be interpreted as an integer"
        ):
            os.pidfd_open("x")
        with self.assertRaisesRegex(ValueError, "Cannot convert negative int"):
            os.pidfd_open(os.getpid(), -1)
        with self.assertRaisesRegex(OverflowError, "too large to convert to C int"):
            os.pidfd_open(2**40)
        with self.assertRaisesRegex(TypeError, "unexpected keyword argument 'x'"):
            os.pidfd_open(1, x=2)


@unittest.skipIf(unix_events is None, "no asyncio.unix_events")
class ChildWatcherTests(unittest.TestCase):
    def test_can_use_pidfd(self):
        self.assertEqual(unix_events.can_use_pidfd(), pidfd_works())

    def test_loop_watcher(self):
        loop = asyncio.new_event_loop()
        try:
            expected = (
                unix_events._PidfdChildWatcher
                if pidfd_works()
                else unix_events._ThreadedChildWatcher
            )
            self.assertIsInstance(loop._watcher, expected)
        finally:
            loop.close()

    def test_subprocess(self):
        async def main():
            proc = await asyncio.create_subprocess_exec(
                sys.executable, "-c", "import sys; sys.exit(7)"
            )
            return await proc.wait()

        for _ in range(3):
            self.assertEqual(asyncio.run(main()), 7)


if __name__ == "__main__":
    unittest.main()
