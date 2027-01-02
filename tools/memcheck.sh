#!/bin/bash
# Run Python scripts under Valgrind's Memcheck, on Linux.
#
#   tools/memcheck.sh SCRIPT.py...     each one's memory errors, or "clean"
#
# The interpreter is built once, into MEMCHECK_DIR (target/memcheck by
# default), with `--cfg weavepy_memcheck`: the system allocator serves it,
# and dead instances aren't kept for reuse, so a use of freed memory shows.
# mimalloc hides such uses, and a test passes with them most of the time.
# JOBS scripts run at once (2), each for LIMIT seconds at most (1,800).
# BUILD=0 keeps the interpreter as it is.
set -euo pipefail
cd "$(dirname "$0")/.."
DIR=${MEMCHECK_DIR:-target/memcheck}
if [ "${BUILD:-1}" != 0 ]; then
    CARGO_INCREMENTAL=0 CARGO_PROFILE_QUICK_SPLIT_DEBUGINFO=off \
        RUSTFLAGS="${RUSTFLAGS:-} --cfg weavepy_memcheck" CARGO_TARGET_DIR=$DIR \
        cargo build --profile quick -p weavepy-cli --bin weavepy >&2
fi
BIN=$DIR/quick/weavepy
OUT=$DIR/reports
mkdir -p "$OUT"
export BIN OUT LIMIT="${LIMIT:-1800}"
one() {
    local name log status=0
    name=$(basename "$1" .py)
    log=$OUT/$name.log
    PYTHONHASHSEED=0 WEAVEPY_FRAME_JIT_SYNC=1 timeout "$LIMIT" \
        valgrind --tool=memcheck --error-limit=no --num-callers=40 \
        --undef-value-errors=no --smc-check=all --main-stacksize=67108864 \
        --max-stackframe=8000000 --log-file="$log" \
        "$BIN" "$1" > "$OUT/$name.out" 2>&1 || status=$?
    if grep -qE "Invalid|Mismatched|overlap" "$log"; then
        echo "$name: $(grep -cE 'Invalid|Mismatched|overlap' "$log") errors, in $log"
    elif [ $status != 0 ]; then
        echo "$name: exit $status, no memory errors (see $OUT/$name.out)"
    else
        echo "$name: clean"
    fi
}
export -f one
printf '%s\n' "$@" | xargs -P "${JOBS:-2}" -I{} bash -c 'one {}'
