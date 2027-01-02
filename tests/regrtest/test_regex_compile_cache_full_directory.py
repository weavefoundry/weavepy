"""The disk cache of compiled regular expressions is one file, which goes
on taking new patterns, comes through damage and processes that write at
once, and replaces the directories that an earlier layout kept each result
in a file of. Matches stay CPython's throughout."""
import os
import subprocess
import sys
import tempfile

PATTERN = r"(?P<w>w%d[a-c]+)\s*(\d+)"

CHILD = r'''
import re, sys
out = []
for i in range(int(sys.argv[2]), int(sys.argv[3])):
    p = re.compile(sys.argv[1] % i)
    m = p.match("w%dabc  42" % i)
    out.append((m.group("w"), m.group(2), p.groups))
print(repr(out))
'''

# How many of the patterns numbered from argv[2] up to argv[3] a later
# process would take from the cache.
HITS = r'''
import re, sys, _sre
from re import _compiler
print(sum(
    _sre._cache_get(_compiler._cache_key(sys.argv[1] % i, 0)) is not None
    for i in range(int(sys.argv[2]), int(sys.argv[3]))
))
'''


def start(env, code, *args):
    return subprocess.Popen(
        [sys.executable, "-c", code, PATTERN, *map(str, args)],
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )


def finish(child):
    out, err = child.communicate()
    assert child.returncode == 0, err
    return out


def run(env, code, *args):
    return finish(start(env, code, *args))


def expected(a, b):
    return repr([("w%dabc" % i, "42", 2) for i in range(a, b)]) + "\n"


def check(env, a, b):
    assert run(env, CHILD, a, b) == expected(a, b)


with tempfile.TemporaryDirectory() as d:
    env = dict(os.environ, WEAVEPY_FROZEN_CACHE=d)
    check(env, 0, 60)
    check(env, 0, 60)
    root = os.path.join(d, "weavepy")
    packs = []
    if os.path.isdir(root):
        packs = [n for n in os.listdir(root) if n.startswith("re-")]
    # (CPython keeps no such cache: the rest is about WeavePy's.)
    if packs:
        assert len(packs) == 1 and packs[0].endswith(".pack"), packs
        pack = os.path.join(root, packs[0])
        assert int(run(env, HITS, 0, 60)) == 60
        # A program of more patterns than a process once stored has them
        # all the next time.
        check(env, 60, 700)
        assert int(run(env, HITS, 0, 700)) == 700
        # What the earlier layout left goes, a few directories at a time.
        old = pack[: -len(".pack")]
        for i in range(20):
            os.makedirs(os.path.join(old, "%02x" % i))
            with open(os.path.join(old, "%02x" % i, "%016x" % i), "wb") as f:
                f.write(b"old")
        check(env, 700, 710)
        left = len(os.listdir(old))
        assert 0 < left < 20, left
        # Processes that store at once leave a file that later ones read.
        children = [start(env, CHILD, 1000, 1000 + 30 * n) for n in (1, 2, 3)]
        for n, child in enumerate(children, 1):
            assert finish(child) == expected(1000, 1000 + 30 * n)
        check(env, 1000, 1090)
        assert int(run(env, HITS, 1000, 1090)) == 90
        # Bytes flipped throughout: some results are lost, none is wrong,
        # and those that are lost are stored again.
        with open(pack, "r+b") as f:
            data = bytearray(f.read())
            for at in range(140_000, len(data), 997):
                data[at] ^= 0x55
            f.seek(0)
            f.write(data)
        hits = int(run(env, HITS, 0, 700))
        assert hits < 700, hits
        check(env, 0, 700)
        assert int(run(env, HITS, 0, 700)) == 700
        # A file that isn't a pack is replaced.
        with open(pack, "wb") as f:
            f.write(b"junk")
        assert int(run(env, HITS, 0, 60)) == 0
        check(env, 0, 60)
        assert int(run(env, HITS, 0, 60)) == 60
print("ok")
