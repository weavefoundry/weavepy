"""`resource`'s "no limit", its conversions, and the configured CPU count."""

import subprocess
import sys
import unittest

try:
    import resource
except ImportError:
    resource = None


@unittest.skipIf(resource is None, "needs the resource module")
class TestLimits(unittest.TestCase):
    def test_no_limit(self):
        want = -1 if sys.platform == "linux" else 2 ** 63 - 1
        if sys.platform in ("linux", "darwin") and sys.maxsize > 2 ** 32:
            self.assertEqual(resource.RLIM_INFINITY, want)

    def test_round_trip(self):
        old = resource.getrlimit(resource.RLIMIT_CORE)
        soft, hard = old
        resource.setrlimit(resource.RLIMIT_CORE, (0, hard))
        try:
            self.assertEqual(
                resource.getrlimit(resource.RLIMIT_CORE), (0, hard))
        finally:
            resource.setrlimit(resource.RLIMIT_CORE, old)
        self.assertEqual(resource.getrlimit(resource.RLIMIT_CORE), old)

    def test_values_that_are_no_limit(self):
        core = resource.RLIMIT_CORE
        for bad, error in (
            ((-2, -1), ValueError),
            ((0, 1 << 70), OverflowError),
            ((0,), ValueError),
            ("ab", TypeError),
            ((1.5, 2), TypeError),
        ):
            with self.assertRaises(error, msg=repr(bad)):
                resource.setrlimit(core, bad)


class TestCpuCount(unittest.TestCase):
    def ask(self, *options):
        out = subprocess.run(
            [sys.executable, *options, "-c",
             "import sys; print(sys._get_cpu_count_config())"],
            capture_output=True, text=True, check=True)
        return out.stdout.strip()

    def test_configured_count(self):
        self.assertEqual(self.ask("-I"), "-1")
        self.assertEqual(self.ask("-X", "cpu_count=3"), "3")


if __name__ == "__main__":
    unittest.main()
