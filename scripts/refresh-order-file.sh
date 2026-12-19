#!/bin/sh
# Refresh crates/weavepy-cli/weavepy.order from callgrind profiles of a
# release build of this source: start-up, some imports, the benchmark
# suite, the bench fixtures and the everyday cases, each run once and
# short. scripts/extend-order-file.py lays the functions they ran out
# (start-up's first and alone, so the pages around them hold nothing
# else), followed by the order's other entries.
#
# The order goes stale without anything failing: a function added since
# the last refresh lands wherever the linker puts it, and on Linux, where
# a fault maps the 64 KiB around the page it touches, a few hundred such
# functions spread over the text add megabytes to every process (CI's
# bench job warns when start-up's share passes a bound). Run this on
# Linux (valgrind runs there; the names serve macOS too) after a release
# build:
#
#     cargo build --release -p weavepy-cli
#     scripts/refresh-order-file.sh [target/release/weavepy]
#
# The binary's path must end in `weavepy` (the profiles are read by that
# name). Profiles are kept in $WEAVEPY_ORDER_PROFILES (default
# target/order-profiles); a profile that is already there is not taken
# again, so remove the directory after a rebuild. Takes about an hour.
# Check the result by building with WEAVEPY_ORDER_FILE=<the new file>
# before committing it.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
BIN=${1:-$ROOT/target/release/weavepy}
OUT=${WEAVEPY_ORDER_PROFILES:-$ROOT/target/order-profiles}
ORDER="$ROOT/crates/weavepy-cli/weavepy.order"
case "$BIN" in
    *weavepy) ;;
    *) echo "the binary's path must end in weavepy: $BIN" >&2; exit 1 ;;
esac
[ -x "$BIN" ] || { echo "no binary at $BIN" >&2; exit 1; }
mkdir -p "$OUT"
cd "$ROOT"

# profile NAME COMMAND...: one run's functions, by their mangled names.
profile() {
    name=$1
    shift
    [ -s "$OUT/cg.$name" ] && return 0
    if ! PYTHONHASHSEED=0 valgrind --tool=callgrind --demangle=no \
        --compress-strings=no --callgrind-out-file="$OUT/cg.$name" \
        "$@" >/dev/null 2>"$OUT/log.$name"; then
        echo "profile $name failed (see $OUT/log.$name)" >&2
        rm -f "$OUT/cg.$name"
    fi
}

profile startup "$BIN" -c pass
profile import-1 "$BIN" -c "import json, re, collections"
profile import-2 "$BIN" -c \
    "import argparse, pathlib, logging, subprocess, os, sys, datetime"
profile import-3 "$BIN" -c \
    "import asyncio, unittest, dataclasses, typing, inspect, decimal, enum"
profile import-4 "$BIN" -c \
    "import urllib.request, email.message, csv, sqlite3, tempfile, shutil, zipfile, hashlib, uuid, random, threading"
for f in tools/pybench/benchmarks/*.py; do
    n=$(basename "$f" .py)
    case "$n" in _*) continue ;; esac
    profile "suite-$n" "$BIN" tools/pybench/harness.py "$n" 2 1
done
for f in crates/weavepy-bench/fixtures/*.py; do
    (
        export WEAVEPY_BENCH_WORK=1
        profile "fixture-$(basename "$f" .py)" "$BIN" "$f"
    )
done
for n in $(sed -n '/^@case$/{n;s/^def \([a-z0-9_]*\)(.*/\1/p;}' \
    tools/pybench/everyday.py); do
    profile "everyday-$n" "$BIN" tools/pybench/everyday.py "$n"
done

# The start-up profile first; the others follow in any order.
set --
for p in "$OUT"/cg.*; do
    [ "$p" = "$OUT/cg.startup" ] || set -- "$@" "$p"
done
python3 scripts/extend-order-file.py "$ORDER" "$ORDER.new" \
    "$OUT/cg.startup" "$@"
mv "$ORDER.new" "$ORDER"
echo "wrote $ORDER from start-up's profile and $# others"
