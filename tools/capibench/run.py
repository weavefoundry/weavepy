#!/usr/bin/env python3
"""Time calls into C extensions on WeavePy and on CPython.

    run.py --weavepy BIN [--base BIN] [--cpython BIN] [--filter TEXT] [-n N]

Prints the nanoseconds of each case of cases.py and the ratios to CPython's,
the largest first, and then the geometric mean.
"""

import argparse
import math
import os
import subprocess

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, "..", "..", "target", "capibench")


def times(binary, count):
    """Each case's nanoseconds, the least of three processes."""
    best = {}
    env = dict(os.environ, PYTHONHASHSEED="0")
    for _ in range(3):
        text = subprocess.run(
            [binary, os.path.join(HERE, "cases.py"), OUT, "time", str(count)],
            env=env, check=True, capture_output=True, text=True).stdout
        for line in text.splitlines():
            name, took = line.split()
            best[name] = min(best.get(name, math.inf), float(took))
    return best


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--weavepy", required=True)
    parser.add_argument("--base")
    parser.add_argument("--cpython", default="python3.14")
    parser.add_argument("--filter", default="")
    parser.add_argument("-n", type=int, default=20000)
    options = parser.parse_args()
    subprocess.run([os.path.join(HERE, "build.sh"), OUT], check=True)
    binaries = [b for b in (options.base, options.weavepy) if b]
    cpython = times(options.cpython, options.n)
    ours = [times(binary, options.n) for binary in binaries]
    rows = [name for name in cpython
            if options.filter in name and all(name in t for t in ours)]
    rows.sort(key=lambda name: -ours[-1][name] / cpython[name])
    for name in rows:
        cells = "".join("%9.1f %6.2fx" % (t[name], t[name] / cpython[name])
                        for t in ours)
        print("%-14s %9.1f %s" % (name, cpython[name], cells))
    means = [math.exp(sum(math.log(t[name] / cpython[name]) for name in rows)
                      / len(rows)) for t in ours]
    print("geometric mean " + "  ".join("%.3fx" % m for m in means))


if __name__ == "__main__":
    main()
