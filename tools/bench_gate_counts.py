#!/usr/bin/env python3
"""After a failed bench gate: where a regressed fixture's time went.

    tools/bench_gate_counts.py --base BASE --new NEW --report bench-report.md
    tools/bench_gate_counts.py --base BASE --new NEW --fixtures attr_access:200000

For each fixture the gate's report lists under REGRESSIONS (or each
`name:work` of --fixtures), runs both binaries under several tier
settings, interleaved, and prints the least and the median of the
fixture's own kernel time and, where `/usr/bin/time -l` reports them
(macOS), the least of the process's instructions retired, cycles elapsed,
and pages reclaimed.

Reading it: equal instruction counts with unequal times point at code
layout or the machine, not at a code path; unequal counts under one
setting name the tier whose work changed (synchronous compiles take the
background compiler's timing out, `WEAVEPY_TIER2=0` and
`WEAVEPY_FRAME_JIT=0` take a tier out). A level least with an unequal
median is a build that's slow in some processes and not in others. The
gate leaves the hash seed random, which one row does too; the others pin
it. A gap that goes with the allocator's purging off is memory given back
to the system and taken again. The first rows start the process as the
gate does, with no `time` around it and the hash seed unset, then with the
host's CPython run in between, then with both binaries copied to paths of
one length: a gap that shows only there comes from how the process was
started, not from what it runs.
"""

import argparse
import os
import re
import shutil
import statistics
import subprocess
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
FIXTURES = os.path.join(ROOT, "crates", "weavepy-bench", "fixtures")

UNSET = {"PYTHONHASHSEED": None}
GATE = "as the gate starts it"
BETWEEN = "the same, CPython in between"
COPIED = "the same, paths of one length"
BARE = (GATE, BETWEEN, COPIED)
SETTINGS = [
    (GATE, UNSET),
    (BETWEEN, UNSET),
    (COPIED, UNSET),
    ("hash seed unset", UNSET),
    ("hash seed random", {"PYTHONHASHSEED": "random"}),
    ("default", {}),
    ("allocator purging off", dict(UNSET, MIMALLOC_PURGE_DELAY="-1")),
    ("synchronous compiles", {"WEAVEPY_FRAME_JIT_SYNC": "1"}),
    ("tier 2 off", {"WEAVEPY_TIER2": "0"}),
    ("frame JIT off", {"WEAVEPY_FRAME_JIT": "0"}),
    ("both off", {"WEAVEPY_TIER2": "0", "WEAVEPY_FRAME_JIT": "0"}),
]


def regressed(report):
    """`(name, work)` of each fixture under the report's REGRESSIONS."""
    text = open(report, encoding="utf-8", errors="replace").read()
    works = dict(re.findall(r"^\| (\w+) \| (\d+) \|", text, re.M))
    tail = text.split("REGRESSIONS:", 1)
    if len(tail) < 2:
        return []
    names = re.findall(r"^\s+(\w+): [\d.]+× vs merge-base", tail[1], re.M)
    return [(n, works[n]) for n in names if n in works]


def run(binary, fixture, work, extra, counters):
    env = dict(os.environ, WEAVEPY_BENCH_WORK=work, PYTHONHASHSEED="0")
    env.update((k, v) for k, v in extra.items() if v is not None)
    for k in ["PYTHONDONTWRITEBYTECODE", *(k for k, v in extra.items() if v is None)]:
        env.pop(k, None)
    cmd = [binary, os.path.join(FIXTURES, fixture + ".py")]
    if counters:
        cmd = ["/usr/bin/time", "-l"] + cmd
    r = subprocess.run(
        cmd, env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True, errors="replace"
    )
    ns = re.search(r"WEAVEPY_BENCH_NS=(\d+)", r.stdout)
    ins = re.search(r"(\d+)\s+instructions retired", r.stderr)
    cyc = re.search(r"(\d+)\s+cycles elapsed", r.stderr)
    pages = re.search(r"(\d+)\s+page reclaims", r.stderr)
    return tuple(int(m.group(1)) if m else None for m in (ns, ins, cyc, pages))


def column(runs, k):
    """The `k`th figure of each of `runs` that has it."""
    return [r[k] for r in runs if r[k] is not None]


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--base", required=True, help="the merge-base binary")
    ap.add_argument("--new", required=True, help="the PR's binary")
    ap.add_argument("--report", help="the gate's report (bench-report.md)")
    ap.add_argument("--fixtures", default="", help="name:work,... instead of a report")
    ap.add_argument("--samples", type=int, default=5)
    args = ap.parse_args()

    todo = [tuple(f.split(":", 1)) for f in args.fixtures.split(",") if f]
    if args.report:
        todo += regressed(args.report)
    if not todo:
        print("no regressed fixtures to measure")
        return 0
    counters = sys.platform == "darwin" and os.access("/usr/bin/time", os.X_OK)

    def cell(new, base, scale, unit):
        if new is None or base is None or base == 0:
            return "n/a"
        return "%.1f%s vs %.1f%s (%.3f×)" % (new / scale, unit, base / scale, unit, new / base)

    print(
        "| fixture | setting | kernel time (PR vs base) | median | instructions | cycles "
        "| page reclaims |"
    )
    print("|---|---|---|---|---|---|---|")
    with tempfile.TemporaryDirectory() as tmp:
        report(todo, args, counters, tmp, cell)
    return 0


def report(todo, args, counters, tmp, cell):
    """Measure and print every row (`tmp` takes the copied binaries)."""
    copies = {}
    for binary, name in ((args.base, "base"), (args.new, "next")):
        os.mkdir(os.path.join(tmp, name))
        copies[binary] = shutil.copy2(binary, os.path.join(tmp, name))
    for name, work in todo:
        for label, extra in SETTINGS:
            runs = {args.base: [], args.new: []}
            timed = counters and label not in BARE
            for _ in range(args.samples):
                for binary in (args.new, args.base, args.base, args.new):
                    path = copies[binary] if label == COPIED else binary
                    runs[binary].append(run(path, name, work, extra, timed))
                if label == BETWEEN:
                    run(sys.executable, name, work, extra, False)

            def pair(k, pick=min):
                return [pick(c) if (c := column(runs[b], k)) else None for b in (args.new, args.base)]

            cells = [
                cell(*pair(0), 1e6, "ms"),
                cell(*pair(0, statistics.median), 1e6, "ms"),
                cell(*pair(1), 1e6, "M"),
                cell(*pair(2), 1e6, "M"),
                cell(*pair(3), 1e3, "k"),
            ]
            print("| %s | %s | %s |" % (name, label, " | ".join(cells)), flush=True)


if __name__ == "__main__":
    sys.exit(main())
