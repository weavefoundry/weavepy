"""The disk cache of compiled regular expressions goes on taking new
patterns however many results its directory already holds: a full shard
drops its oldest results to make room, and the results an earlier layout
kept beside the shards (which stopped all storing once there were 4,096
of them) are removed a few at a time. Matches stay CPython's throughout."""
import os
import subprocess
import sys
import tempfile

PATTERN = r"(?P<w>w%d[a-c]+)\s*(\d+)"

CHILD = r'''
import re, sys
out = []
for i in range(int(sys.argv[2])):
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


def run(env, code, *args):
    r = subprocess.run(
        [sys.executable, "-c", code, PATTERN, *map(str, args)],
        env=env,
        capture_output=True,
        text=True,
    )
    assert r.returncode == 0, r.stderr
    return r.stdout


def expected(n):
    return repr([("w%dabc" % i, "42", 2) for i in range(n)]) + "\n"


with tempfile.TemporaryDirectory() as d:
    env = dict(os.environ, WEAVEPY_FROZEN_CACHE=d)
    assert run(env, CHILD, 60) == expected(60)
    assert run(env, CHILD, 60) == expected(60)
    root = os.path.join(d, "weavepy")
    kinds = [n for n in os.listdir(root) if n.startswith("re-")] if os.path.isdir(root) else []
    # (CPython keeps no such cache: the rest is about WeavePy's.)
    if kinds:
        top = os.path.join(root, kinds[0])

        def shards():
            return [p for p in (os.path.join(top, n) for n in os.listdir(top)) if os.path.isdir(p)]

        def flat():
            return [n for n in os.listdir(top) if os.path.isfile(os.path.join(top, n))]

        assert shards() and not flat(), os.listdir(top)
        assert int(run(env, HITS, 0, 60)) == 60
        limit = max(len(os.listdir(s)) for s in shards())
        assert limit <= 16, limit
        # Fill every shard there is far past what a shard holds, with
        # results older than the real ones, and leave what the earlier
        # layout would have beside them: more than it ever stored.
        for s in shards():
            for i in range(40):
                path = os.path.join(s, "%016x" % (i + 1))
                with open(path, "wb") as f:
                    f.write(b"junk")
                os.utime(path, (1_000_000_000 + i, 1_000_000_000 + i))
        for i in range(4200):
            with open(os.path.join(top, "%016x" % (0xABC000 + i)), "wb") as f:
                f.write(b"old")
        # New patterns are still stored...
        assert run(env, CHILD, 120) == expected(120)
        assert int(run(env, HITS, 60, 120)) == 60
        # ... the real results of the first runs outlived the older junk
        # wherever a shard had to make room ...
        assert int(run(env, HITS, 0, 60)) == 60
        trimmed = [s for s in shards() if len(os.listdir(s)) <= 16]
        assert trimmed, [len(os.listdir(s)) for s in shards()]
        # ... and some of the earlier layout's files are gone, not all at
        # once.
        left = len(flat())
        assert 0 < left < 4200, left
        assert run(env, CHILD, 120) == expected(120)
print("ok")
