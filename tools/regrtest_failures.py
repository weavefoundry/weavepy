#!/usr/bin/env python3
"""Print what the tests of a regrtest report that didn't pass wrote.

    python3 tools/regrtest_failures.py [target/regrtest/regrtest.json] [LINES]

The Markdown report has one line for a test. This prints the last LINES
(30) of the output of each one that didn't pass and wasn't expected not
to, so that a CI log tells why it failed.
"""

import json
import sys


def main(argv):
    path = argv[1] if len(argv) > 1 else "target/regrtest/regrtest.json"
    lines = int(argv[2]) if len(argv) > 2 else 30
    try:
        with open(path, encoding="utf-8") as f:
            reports = json.load(f)["reports"]
    except FileNotFoundError:
        print(f"no report at {path}")
        return 0
    failed = [
        r for r in reports if r["status"] != "pass" and r["status"] != r.get("expected")
    ]
    for r in failed:
        tail = (r.get("detail") or "").rstrip().splitlines()[-lines:]
        print(f"=== {r['label']}: {r['status']} after {r['duration_ms']} ms")
        for line in tail:
            # (A console of another encoding prints what it can.)
            print("    " + line.encode("ascii", "backslashreplace").decode("ascii"))
    print(f"{len(failed)} of {len(reports)} tests didn't pass")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
