"""The POSIX TZ strings that end TZif files, and what importing `zoneinfo`
and making a zone bring in."""

import io
import struct
import subprocess
import sys
import unittest
from datetime import datetime, timedelta, timezone
from zoneinfo import ZoneInfo


def zone(text):
    """A zone with no transitions, whose rule is `text`."""
    head = b"TZif2" + bytes(15) + struct.pack(">6l", 0, 0, 0, 0, 1, 4)
    body = struct.pack(">lbb", 0, 0, 0) + b"UTC\0"
    data = head + body + head + body + b"\n" + text.encode() + b"\n"
    return ZoneInfo.from_file(io.BytesIO(data), key="t")


class TZStringTests(unittest.TestCase):
    def test_rules(self):
        def hours(text, *when):
            at = datetime(*when, tzinfo=zone(text))
            return at.tzname(), at.utcoffset() / timedelta(hours=1)

        us = "EST5EDT,M3.2.0,M11.1.0"
        for text, when, expected in [
            ("UTC0", (2030, 1, 1), ("UTC", 0)),
            ("<+03>-3", (2030, 1, 1), ("+03", 3)),
            ("<-0330>+3:30", (2030, 1, 1), ("-0330", -3.5)),
            ("ABC-5:30:36", (2030, 1, 1), ("ABC", 5.51)),
            (us, (2030, 1, 1), ("EST", -5)),
            (us, (2030, 7, 1), ("EDT", -4)),
            (us, (2030, 3, 10, 3), ("EDT", -4)),
            (us, (2030, 3, 10, 1, 59), ("EST", -5)),
            ("IST-1GMT0,M10.5.0,M3.5.0/1", (2030, 1, 1), ("GMT", 0)),
            ("IST-1GMT0,M10.5.0,M3.5.0/1", (2030, 7, 1), ("IST", 1)),
            ("AAA3BBB,J60/2:00:01,J300/2", (2030, 7, 1), ("BBB", -2)),
            ("AAA3BBB1:30,0/0,365/167:59:59", (2030, 7, 1), ("BBB", -1.5)),
            ("<-03>3<-02>,M3.5.0/-2,M10.5.0/-1", (2030, 7, 1), ("-02", -2)),
        ]:
            with self.subTest(text, when=when):
                name, offset = hours(text, *when)
                self.assertEqual(name, expected[0])
                self.assertAlmostEqual(offset, expected[1])

    def test_strings_that_are_not_rules(self):
        for text in [
            "5",
            "E",
            "EST",
            "<+03-3",
            "<>3",
            "EST5EDT",
            "EST5:0",
            "EST5:000",
            "EST1234",
            "EST25",
            "EST5,M3.2.0,M11.1.0",
            "EST5EDT,M3.2.0",
            "EST5EDT,M3.2.0,M11.1.0,M12.1.0",
            "EST5EDT,M3.2,M11.1.0",
            "EST5EDT,M3.2.0.1,M11.1.0",
            "EST5EDT,M333.2.0,M11.1.0",
            "EST5EDT,M.2.0,M11.1.0",
            "EST5EDT,M13.2.0,M11.1.0",
            "EST5EDT,M3.2.0/,M11.1.0",
            "EST5EDT,M3.2.0/168,M11.1.0",
            "EST5EDT,J0,J300",
            "EST5EDT,J,J300",
            "EST5EDT,1000,J300",
            "EST5 EDT,M3.2.0,M11.1.0",
            "EST5EDT,M3.2.0,M11.1.0 ",
        ]:
            with self.subTest(text):
                with self.assertRaises(ValueError):
                    zone(text)

    @unittest.skipUnless(sys.implementation.name == "weavepy", "WeavePy's own module")
    @unittest.skipIf(sys.platform == "darwin", "sysconfig brings it in there")
    def test_what_a_zone_brings_in(self):
        code = (
            "import sys; before = set(sys.modules); import zoneinfo\n"
            "try:\n"
            "    zoneinfo.ZoneInfo('America/New_York')\n"
            "except zoneinfo.ZoneInfoNotFoundError:\n"
            "    pass\n"
            "print('re' in sys.modules and 're' not in before)"
        )
        out = subprocess.run(
            [sys.executable, "-I", "-S", "-c", code], capture_output=True, text=True
        )
        self.assertEqual((out.stdout.strip(), out.stderr), ("False", ""))


if __name__ == "__main__":
    unittest.main()
