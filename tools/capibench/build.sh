#!/bin/sh
# build.sh DIR: compile the extensions of cases.py into DIR.
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
INCLUDE=$HERE/../../crates/weavepy-capi/include
mkdir -p "$1/include"
case $(uname) in
    Darwin) SHARED="-bundle -undefined dynamic_lookup" SYSTEM=macos ;;
    *) SHARED="-shared" SYSTEM=linux ;;
esac
cp "$INCLUDE/pyconfig/pyconfig-$SYSTEM.h" "$1/include/pyconfig.h"
for name in arrays functions methods; do
    # shellcheck disable=SC2086
    ${CC:-cc} $SHARED -fPIC -O2 -w -I"$1/include" -I"$INCLUDE/cpython314" \
        "$HERE/$name.c" -o "$1/$name.so"
done
