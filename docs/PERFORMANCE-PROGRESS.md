# Performance progress

This note tracks the work to make WeavePy significantly faster than CPython
3.14 on realistic workloads, measured by wall time with a profile-guided
build, plus peak memory and startup. It records where WeavePy stands, the
plan, what's done, and what's next, so a new session can pick up the work.

## Where WeavePy stands

Measured on November 19, 2026, at `c69d14ad` (PR #112), a PGO build from a
fresh training run against CPython 3.14.8 (load averages between 2 and 5).
The everyday battery: 0.966 times CPython's time over three runs (0.956,
0.957 and 0.984), against 1.258 at `83efee9b` four days earlier. WeavePy is
ahead on 28 of the 54 cases, past one and a half times CPython's time on 5
and past twice on one: `threading_queue_ops` 2.2, `argparse_ops` 1.9,
`inspect_typing_ops` 1.7, `email_html_ops` 1.6, `exceptions_ops` 1.5. A plain
release build of the same tree reads 1.18: the profile-guided layout is
worth a fifth of the battery's time (see the instruction-cache figures
under "Done"). The suite, with the `83efee9b` PGO build in the same run:
warm time 0.843 (that build 0.851), cold time 0.957 (0.952), peak RSS 1.183
(1.144) by the suite's runner and 1.172 (1.174) with footprint 1.252
(1.269) by three runs a workload under `/usr/bin/time`; the new build runs
the suite in 0.990 of the older one's warm time. The published 1.13 for
peak RSS doesn't reproduce with either build today: CPython's own figure
moves between sessions.

Measured on November 20, 2026, at `f96980aa` (PR #112), a PGO build beside
the `c69d14ad` one in the same runs: the battery in 0.996 of that build's
time (best of three runs a case), `threading_queue_ops` at 1.9 times
CPython's time where it was 2.2. Against CPython this session read both
builds about a tenth slower than the day before's (1.04 to 1.12 a run for
each), so the 0.97 above stands as the last quiet-machine figure. What the
day's work moves is outside the battery: a program with a second thread
(under 1% slower than without one, from 13% to 55%), a thread back from a
blocking call (the GIL after one switch interval, not two), a contended lock
(handed to its waiter after 5 ms), and attribute-heavy loops in tier 2 (the
`attr_access` fixture at 0.66 of its instructions), and dicts that lose keys
from the front or the middle (an LRU cache, a queue of pending work: one to
two orders of magnitude slower than CPython before, level to twice its time
now).

Measured on November 15, 2026, at `83efee9b` (PR #112), a PGO build
against CPython 3.14.8 on a host that wasn't idle (load averages between
2 and 9). The everyday battery: 1.258 times CPython's time over three runs
(1.236, 1.258 and 1.265), within the earlier build's spread; by
instructions (synchronous compiles, quick builds) 1.282 times CPython's
against 1.297 at the start of the day. WeavePy is ahead on 21 cases (20
before), past twice CPython's time on 9 and past three times on none (2
before): `file_read_binary_chunks` 2.9, `class_features` 2.9,
`enum_dataclass_ops` 2.8, `email_html_ops` 2.7, `configparser_ops` 2.7,
`threading_queue_ops` 2.7, `inspect_typing_ops` 2.7, `bigint_ops` 2.2 and
`argparse_ops` 2.1. The suite in the same session: warm time 0.842, cold
time 0.952, peak RSS 1.129. The commits after `83efee9b` (see "Done")
weren't in the build.

Measured on November 15, 2026, at `98339f92` (PR #112), two PGO builds of
that commit on the same idle host against CPython 3.14.8: one from the
usual training, one from a training that also runs the everyday battery
(the training now does, see "Done"). The everyday battery: 1.228 times
CPython's time over two runs (1.228 and 1.227) for the battery-trained
build, 1.265 (1.252 and 1.278) for the other, against 1.357 at
`2ce79fa5`. WeavePy is ahead on 20 cases (17 before), past twice CPython's
time on 9 (12 before) and past three times on 2: `enum_dataclass_ops` 3.1
and `class_features` 3.1, then `email_html_ops` 2.8,
`file_read_binary_chunks` 2.8 (its time is in the reads),
`inspect_typing_ops` 2.6, `threading_queue_ops` 2.6 (3.4 before),
`configparser_ops` 2.5 and `argparse_ops` 2.5. The suite in the same
session, battery-trained build: warm time 0.847, cold time 0.955, peak RSS
1.135, and 1.000 of the other build's time, so the battery in the
training costs the suite nothing. The commits after `98339f92` (see
"Done") weren't in either build.

Measured on November 14, 2026, at `2ce79fa5` (PR #112), a PGO build from a
fresh training run against CPython 3.14.8 on the same idle host, beside
the November 13 PGO build PR #110's figures came from. The everyday
battery: 1.357 times CPython's time over two runs (1.345 and 1.369),
against 1.431 for the earlier build in the same session. WeavePy is
ahead on 17 cases (16 before), past twice CPython's time on 12 (14
before) and past three times on 5: `inspect_typing_ops` 4.0,
`threading_queue_ops` 3.4, `class_features` 3.3, `weakref_gc_ops` 3.2
and `file_read_binary_chunks` 3.0 (1.5 by instructions: its time is in
the reads). The cases this PR went after moved the most:
`datetime_time_ops` 2.02 to 0.75, `bytes_ops` 2.36 to 1.36, `csv_ops`
2.15 to 1.40, `threading_queue_ops` 4.11 to 3.38, `glob_fnmatch` 1.61 to
1.36. The suite in the same session: warm time 0.849, cold time 0.949,
peak RSS 1.123, and 1.004 of the earlier build's time, so the battery's
fixes cost the suite nothing. The commits after `2ce79fa5` (see "Done")
weren't in that build; by instructions on quick builds the battery
stands at 1.34 times CPython's against 1.45 at the start of this PR.

Measured on November 13, 2026, at `4e230310` (this PR), a PGO build from a
fresh training run against CPython 3.14.8 on the same idle host. The
benchmark suite: warm time 0.850, cold time 0.959, peak RSS 1.137, and
0.996 of the time of the last PGO build measured here (`d1f48c5c`) in the
same run, so nothing in between cost the suite anything. WeavePy is ahead
on 22 of the 33 workloads warm and 17 cold; the best warm times are
`scimark` 0.51, `pickle_roundtrip` 0.57 and `raytrace` 0.60, the worst
`async_tree` 1.25, `sudoku` 1.14, `context_managers` 1.12 and `deepcopy`
1.11. Whole processes take 0.90 of CPython's time, `-c pass` 0.70 to 0.75
(see "Measurement notes" for why that is a range), peak RSS is 1.14 and
peak footprint 1.22 of CPython's (1.14 and 1.22 for the earlier build in
the same run).

The everyday battery (`tools/pybench/everyday.py`, 54 cases), which is
where this part of the PR worked: 1.44 times CPython's time on average
over two runs (1.45 and 1.43), against 1.79 for the earlier build in the
same session. WeavePy is ahead on 12 cases (9 before), past twice
CPython's time on 14 (18 before) and past three times on 5 (11 before):
`threading_queue_ops` 4.2, `inspect_typing_ops` 3.9, `weakref_gc_ops`
3.3, `class_features` 3.3 and `enum_dataclass_ops` 3.3. The cases this PR
went after moved the most: reading a file's lines 117 to 0.88, writing
them 13.6 to 0.84, `os_listdir_walk` 3.6 to 1.5, `print_to_buffer` 1.9 to
1.0, `csv_ops` 3.3 to 1.9, `threading_queue_ops` 5.8 to 4.2,
`enum_dataclass_ops` 4.1 to 3.3, `datetime_time_ops` 2.6 to 2.0,
`argparse_ops` 3.2 to 2.5, `math_ops` 1.4 to 0.93. The library cases
nobody has broken down yet (`inspect` and `typing`, `weakref`, `email`,
`configparser`, `asyncio`) are where they were. So: ahead of CPython on
the suite, still well behind it on a good part of ordinary library code,
and "Next" below is ordered by that.

Measured earlier on November 13, 2026 (this PR, quick builds, no fresh PGO run):
the benchmark suite's figures below still hold, but they aren't the whole
picture. A battery of 53 everyday operations
(`tools/pybench/everyday.py`: file and directory work, text, data
formats, containers, classes, threads, common library modules) put
WeavePy at 1.83 times CPython's time on average when it was first run,
with `class_features` and `enum_dataclass_ops` near 8 times,
`threading_queue_ops` 5.8, `os_listdir_walk` 4.8 and a dozen more past 3.
Before that, reading a file a line at a time was 360 times slower than
CPython and writing one 45 times, which no benchmark here had touched.
The I/O gaps are closed (see "Done"), as are the first few of the
battery's; most of it is still open and is the work's next target (see
"Next"). The battery hasn't been rerun as a whole since those fixes, and
its first run was on a loaded machine, so treat its ratios as a ranking.

Measured later on November 12, 2026, at `d1f48c5c` (this PR), a PGO build
from a fresh training run under Rust 1.100 against CPython 3.14.8 on the
same host: warm time 0.845, cold time 0.947, peak RSS 1.140. Against the
build below (`11c293b4`) in the same run the suite's time is 0.996: the
commits since are about operations the suite doesn't run (see "Done"), and
it shows. Whole processes take 0.90 of CPython's time (0.899 against
0.907 for the earlier build in one interleaved run), `-c pass` 0.70 (19.5
ms against 27.7). Peak RSS is 1.131 of CPython's and peak footprint 1.208
in one run of all three, against 1.112 and 1.199 for the earlier build:
all of that difference is `async_tree`, whose peak footprint reads 49 MB
in this build and 40 MB in the earlier one (see "What the measurements
say"). WeavePy is ahead on 22 of the 33 workloads warm and 18 cold. The
best warm times are `scimark` 0.52, `pickle_roundtrip` 0.55,
`json_roundtrip` and `unpack_sequence` 0.62, `raytrace` 0.63 and
`float_points` 0.64; the worst `async_tree` 1.28, `context_managers`
1.14, `collections_mix` 1.09, `deepcopy` 1.07 and `logging_mix` 1.06. The
worst cold times are `async_tree` 1.42, `stdlib_utils` 1.35,
`logging_mix` 1.24 and `tomllib_loads` 1.23.

Measured on November 12, 2026, at `11c293b4` (this PR), a PGO build from a
fresh training run against CPython 3.14.8 on the same host: warm time
0.854, cold time 0.961, peak RSS 1.124. The build two commits earlier
(`3765dc75`, the same training, before the early release of finished
code) read 0.845, 0.945 and 1.215 an hour before: the times differ by
what two runs do, and an interleaved A/B of the release puts them level.
Whole processes (start-up, import, the first call and three more) take
0.90 of CPython's time, `-c pass` 0.74, and a script that imports a
module of its own 0.75 (0.86 before: see "Done"). Peak footprint is 1.22
of CPython's (1.23 for `3765dc75` in the same session; CPython's own
footprint read lower when the ratio was first measured, at 1.29).
Against the build this PR started the day with (`672cca59`) the cold
time moved (0.977 then), with whole processes (0.95 then); peak RSS was
1.08 there for a release that cost short processes time (see "Done"),
1.22 without it, and is 1.12 now. WeavePy is ahead on 23 of the 33
workloads warm and 18 cold. The best warm times are `scimark` 0.50,
`pickle_roundtrip` 0.57, `raytrace` and `unpack_sequence` 0.60, and
`float_points` and `json_roundtrip` 0.62; the worst `async_tree` 1.19 to
1.25, `context_managers` 1.13, `class_creation` 1.08 to 1.10, and
`deepcopy` and `closures_decorators` 1.07 to 1.10. The worst cold times
are `async_tree` 1.38, `logging_mix` 1.37, `stdlib_utils` 1.30,
`tomllib_loads` 1.27 and `mini_interpreter` 1.25.

Measured earlier on November 12, 2026, at `672cca59` (this PR), a PGO build against
CPython 3.14.8 on the same host: warm time 0.854, cold time 0.977, peak RSS
1.081 (1.266 on November 10). Whole processes (start-up, import, the first
call and three more) take 0.95 of CPython's time, and `-c pass` 0.73. Peak
footprint, the private memory a process dirties, is 1.29 of CPython's and
is the memory figure to watch from here: see "Done". Against the build
this PR started from, in the same session, warm time is 0.858 against
0.863 and cold 0.973 against 0.978, so the time ratios moved little; what
changed is where the memory and the first-call time are known to go. The
best warm times are `scimark` 0.50, `pickle_roundtrip` 0.54, `raytrace`
0.62, `json_roundtrip` and `unpack_sequence` 0.63; the worst `async_tree`
1.25, `context_managers` 1.14, `deepcopy` 1.13 and `closures_decorators`
1.07. The worst cold times are `async_tree` 1.53, `stdlib_utils` 1.29,
`logging_mix` 1.26, `class_creation` and `tomllib_loads` 1.25.

Measured on November 10, 2026, at `57960cea` (PR #107, merged into `main`
as `0d8f6b62` on November 11), a PGO build against CPython 3.14.8 on the
same host: warm time 0.873, cold time 0.980, peak memory 1.266. The best
warm times are `scimark` 0.51, `pickle_roundtrip` and `unpack_sequence`
0.59, `float_points` 0.62 and `raytrace` 0.64; the worst `async_tree`
1.27, `logging_mix` 1.15, `context_managers` 1.14 and `deepcopy` 1.12.
The checkpoints under "Done" record the later builds, whose ratios to
CPython aren't comparable because CPython's own numbers moved between
sessions.

Measured on November 9, 2026, at `b88adc0f` (PR #107), a PGO build against
CPython 3.14 on the same host: warm time 0.900, cold time 1.024, peak memory
1.257. Against the November 8 PGO build (`1cef5111`), measured directly in
the same session, peak RSS is 0.981 (all 33 workloads lower: `sqlite_queries`
0.96, `scimark` 0.975), and warm time is level but for `nqueens`, whose
1.59 is the alignment cliff described under "Done" (this binary's path puts
pybench's environment on it; the November 8 binary's didn't). CPython's own
peak RSS measured about 2% lower this session, so the memory ratio reads
level. The worst warm times are `async_tree` 1.46, `context_managers` 1.21,
`logging_mix` 1.14 and `deepcopy` 1.11; the worst cold `async_tree` 1.83,
`stdlib_utils` 1.45 and `logging_mix` 1.38.

Measured on November 8, 2026, at `1cef5111` (PR #107), a PGO build against
CPython 3.14 on the same host, interleaved in one session: warm time 0.885,
cold time 1.031, peak memory 1.258. Since November 6's 0.916 the warm time
moved most on `exceptions` (1.02 now), `class_creation` (1.04),
`stdlib_utils` and `tomllib_loads` (1.05 and 1.06). The worst warm times
are `async_tree` 1.50, `context_managers` 1.19, `deepcopy` 1.13,
`logging_mix` 1.11 and `closures_decorators` 1.10; the best `scimark`
0.51, `pickle_roundtrip` and `unpack_sequence` 0.59, `float_points` 0.62
and `raytrace` 0.64. On release builds (not PGO) the suite took 0.981 of
`a60298cb`'s cycles.

Measured in the evening of November 6, 2026, at `e6cd488b` (PR #107), a PGO
build against CPython 3.14 on the same host: warm time 0.916, cold time 1.033,
peak memory 1.268, instructions 0.940 (on a release build). Since `02c5de6e`
`class_creation` moved from 1.31 to 1.05 warm and 1.60 to 1.30 cold, as `exec`
reuses the code `dataclasses` and `namedtuple` compile, and compiles cost less
throughout. The worst warm times are `async_tree` 1.52, `context_managers`
1.22, `tomllib_loads` 1.21, `deepcopy` 1.19, `stdlib_utils` and `logging_mix`
1.17; the worst cold times `async_tree` 2.02 and `stdlib_utils` 1.55. With
in-line string compares and indexing (`289c1dd8`) the next PGO run read warm
0.917, cold 1.022 and peak memory 1.278, `tomllib_loads` 1.09 warm.

Measured later on November 6, 2026, at `02c5de6e` (PR #107), a PGO build
against CPython 3.14 on the same host, interleaved in one session: warm time
0.934, cold time 1.049, peak memory 1.278. Since `d07a0969` the moves are
`context_managers` 1.40 to 1.25, `logging_mix` 1.23 to 1.16, `deepcopy` 1.21
to 1.17, `oo_patterns` 1.02 to 0.95 and `chaos` 0.89 to 0.84. The worst warm
times are `async_tree` 1.61, `class_creation` 1.31, `context_managers` 1.25,
`tomllib_loads` and `deepcopy` 1.17, `logging_mix` 1.16 and `stdlib_utils`
1.14.

Measured on November 6, 2026, at `d07a0969` (PR #107), a PGO build against
CPython 3.14 on the same host, interleaved in one session: warm time 0.948
(geomean of 33 workloads), cold time 1.059, peak memory 1.262, and 0.961 of
CPython's instructions. Since November 4's `11c639e5` (0.994 warm, 1.125
cold) the worst have moved most: `exceptions` 1.30 to 1.10, `stdlib_utils`
1.31 to 1.15, `logging_mix` 1.36 to 1.23, `deepcopy` 1.35 to 1.21 and
`class_creation` 1.43 to 1.34. The worst warm times are now `async_tree`
1.61, `context_managers` 1.40, `class_creation` 1.34, `logging_mix` 1.23,
`deepcopy` 1.21, `tomllib_loads` 1.17, `stdlib_utils` 1.15 and `nqueens`
1.15; the best are `pickle_roundtrip` 0.57, `scimark` 0.61,
`unpack_sequence` 0.62, `json_roundtrip` 0.67 and `raytrace` 0.68. Peak
memory is highest where many instances live (`async_tree` 1.60,
`generators_tree` 1.50, `class_creation` 1.44): an instance with three
attributes takes about 200 bytes against CPython's 130, its values a block
of their own beside a 112-byte `PyInstance`.

Measured later on November 4, 2026, at `11c639e5` (PR #107) with the
iterator drain on top, a PGO build against CPython 3.14 on the same host,
interleaved in one session: warm time 0.994 (geomean of 33 workloads), cold
time 1.125, peak memory 1.252, and 0.987 of the morning's PGO build's warm
time (`unpack_sequence` 0.88, `exceptions` 0.90, `context_managers` 0.93,
`sudoku` 0.94). The worst warm times are `async_tree` 1.62,
`context_managers` 1.46, `class_creation` 1.43, `logging_mix` 1.36,
`deepcopy` 1.35, `stdlib_utils` 1.31 and `exceptions` 1.30; the best are
`pickle_roundtrip` 0.58, `scimark` 0.60, `unpack_sequence` 0.62,
`json_roundtrip` 0.67 and `raytrace` 0.71.

Measured on November 4, 2026, at `fde9136e` (PR #107), a PGO build against
CPython 3.14 on the same host, interleaved in one session: warm time 1.001
(geomean of 33 workloads), cold time 1.117, peak memory 1.288. Against the
same day's PGO build of `68eb753c` it reads 1.010 with every workload's
instructions unchanged (the day's fixes are paths the suite barely runs), so
the difference is layout noise. The worst warm times are `async_tree` 1.59,
`context_managers` 1.54, `class_creation` 1.42, `stdlib_utils` 1.39,
`deepcopy` 1.38, `logging_mix` 1.37 and `exceptions` 1.36; the best are
`pickle_roundtrip` 0.59, `scimark` 0.62, `json_roundtrip` 0.66,
`unpack_sequence` 0.68 and `decimal_telco` 0.73. Instructions alone don't
explain the worst: `oo_patterns` retires 1.05 times CPython's instructions
and takes 1.18 times its time, `stdlib_utils` 1.20 and 1.39.

Measured on November 3, 2026, at `197a820f` (PR #107, `perf/beyond-parity`),
on the same host and CPython, both WeavePy binaries profile-guided and
interleaved with CPython in one session. The base is `main`'s PGO build
(`24afc77b`, PR #102).

| Measure | `main` | PR #107 | PR #107 / `main` |
| --- | ---: | ---: | ---: |
| Warm time, 33 workloads (geomean) | 1.023 | 1.015 | 0.992 |
| Cold time (first call, including compilation) | 1.211 | 1.134 | 0.937 |
| Peak resident memory | 1.492 | 1.275 | 0.855 |

The JITs generate code through `weavepy-codegen`, WeavePy's own one-pass code
generator, in place of Cranelift (see "Done"). Peak memory falls on every
workload, by 2 to 3 MB on most. The worst warm times are `class_creation`
1.74, `context_managers` 1.57, `async_tree` 1.47, `deepcopy` 1.43,
`logging_mix` 1.39, `stdlib_utils` 1.36 and `exceptions` 1.32; the best are
`pickle_roundtrip` 0.58, `scimark` 0.65, `json_roundtrip` 0.66, `unpack_sequence`
0.73 and `raytrace` 0.74. `class_creation` read 1.17 times `main`'s in this run
though its instructions are even. On the CI bench gate's fixtures the PR's
suite geomean is 0.912 of its merge base's on Ubuntu.

The earlier checkpoints follow.

Measured on October 30, 2026, at `24afc77b` (PR #102, `perf/step-change`,
stacked on PR #101), on the same host and CPython, both WeavePy binaries
profile-guided and interleaved with CPython in one idle session. The base is
PR #101's PGO binary (`ba518cf0`).

| Measure | PR #101 | PR #102 | PR #102 / PR #101 |
| --- | ---: | ---: | ---: |
| Warm time, 33 workloads (geomean) | 1.089 | 1.001 | 0.919 |
| Cold time (first call, including compilation) | 1.334 | 1.191 | 0.893 |
| Peak resident memory | 1.577 | 1.432 | 0.908 |
| Instructions (quick build) | 1.156 | 1.037 | 0.897 |

A second suite run in the same session measured warm 1.011, cold 1.169 and
peak memory 1.463, so warm time is at parity with CPython's within this
machine's noise, not past it. Against PR #101, warm time moved most on `go`
and `raytrace` 0.69, `deepcopy` 0.73, `tomllib_loads` 0.76, `generators_tree`
0.81, `chaos` 0.82, `coroutines` 0.83 and `context_managers` 0.84. Sixteen
workloads beat CPython's warm time in that run (`pickle_roundtrip` 0.56,
`decimal_telco` 0.58, `oo_patterns` 0.63, `scimark` 0.65, `json_roundtrip`
0.68, `raytrace` and `unpack_sequence` under 0.75), though single workloads
moved by up to 40% between the two runs (`oo_patterns` 0.63 and 1.04). The worst
are `async_tree` 1.67, `context_managers` 1.66, `stdlib_utils` 1.50, `nqueens`
1.49, `logging_mix` 1.44, `class_creation`, `deepcopy` and `exceptions` 1.41.
Some workloads read slower than PR #101 in that run (`decimal_telco` 1.22,
`mini_interpreter` 1.15, `closures_decorators`, `nqueens` and `sorting` 1.09),
though their instructions are lower or within 1% and `decimal_telco` read 0.58
and 0.72 of CPython's in the two runs, so single wall-time ratios here are noisy.
Linux's peak memory is higher than these macOS numbers (see "Memory on Linux").

The earlier checkpoints follow.

Measured on October 29, 2026, at `faa68a33` (PR #102,
`perf/step-change`, stacked on PR #101), on the same host and CPython,
both WeavePy binaries profile-guided and interleaved with CPython in one
idle session. The base is PR #101's PGO binary (`ba518cf0`).

| Measure | PR #101 | PR #102 |
| --- | ---: | ---: |
| Warm time, 33 workloads (geomean) | 1.113 | 1.098 |
| Cold time (first call, including compilation) | 1.366 | 1.261 |
| Peak resident memory | 1.670 | 1.688 |
| Instructions (quick build) | 1.156 | 1.145 |

Against PR #101, cold time is 0.923 (`tomllib_loads` 0.73, `go` 0.81,
`text_processing` 0.82, `nqueens` 0.84, `async_tree` and
`generators_tree` 0.85), warm time 0.987 (`generators_tree` 0.84,
`nqueens` 0.86, `coroutines`, `pickle_roundtrip` and `stdlib_utils`
0.91), and peak memory 1.011: start-up and imports are smaller (`-c pass`
9.95 to 9.16 MB, the harness's imports 16.7 to 15.8 MB), but a workload
that compiles keeps about 2 MB more for the background compiler. Eleven
workloads beat CPython's warm time (`pickle_roundtrip` 0.56,
`json_roundtrip` 0.68, `scimark` 0.70, `decimal_telco` 0.71), and
`coroutines`, `graph_search` and `text_processing` are within 1% of it.

The earlier checkpoints follow.

Measured on October 28, 2026, at `e4112942` (PR #101,
`perf/beat-cpython-everywhere`), on the macOS x86-64 development host
(Intel Core i9-9980HK), against CPython 3.14.8, with both WeavePy binaries
profile-guided and every run interleaved with CPython's in one session (the
machine idle). The base is `main` at `5cfae8d9`. Ratios are WeavePy over
CPython; below 1.00 means WeavePy is faster or smaller.

| Measure | Base `5cfae8d9` | PR #101 |
| --- | ---: | ---: |
| Warm time, 33 workloads (geomean) | 1.208 | 1.104 |
| Cold time (first call, including compilation) | 1.447 | 1.359 |
| Peak resident memory | 1.751 | 1.639 |
| Instructions (quick build) | 1.245 | 1.157 |

Against the base, warm time is 0.914, cold time 0.939 and peak memory
0.936. CPython's own peak memory moves between sessions (this session's
base measured 1.751 times it, an earlier one 1.648), so memory is best
compared with the base in the same run. Twelve workloads beat CPython's
warm time (`pickle_roundtrip` 0.60, `json_roundtrip` and `scimark` 0.67,
`decimal_telco` 0.71, `unpack_sequence` 0.74, `xml_etree` 0.79,
`float_points`, `regex_mix` and `sqlite_queries` 0.84, `graph_search` 0.92,
`raytrace` 0.93, `sorting` 0.96) and `bytes_codecs` is even. The worst are
`async_tree` 1.92, `context_managers` 1.89, `stdlib_utils` 1.78, `deepcopy`
1.65, `logging_mix` 1.52, `tomllib_loads` 1.46, and `go` and
`class_creation` 1.44.

The earlier checkpoint follows.

Measured on October 20, 2026, at `4a2ca7f` (`main`), on the macOS x86-64
development host (Intel Core i9-9980HK), against CPython 3.14.8. The WeavePy
binary is profile-guided (`tools/pgo/build.sh`). Ratios are WeavePy over
CPython; below 1.00 means WeavePy is faster or smaller.

| Measure | Ratio |
| --- | ---: |
| Warm time, 33 workloads (geomean) | 1.28 |
| Cold time (first call, including compilation) | 1.51 |
| Peak resident memory | 1.71 |
| `-c pass` startup | 0.74 (19.2 ms against 25.9 ms) |
| Importing `json`, `re`, `collections`, `dataclasses` | 1.11 time, 1.38 memory |

All the work below is merged (PRs #86 to #99, October 23). A PGO build of
`main` at `1291398f` (everything but the last three, #97, #93 and #94),
measured head to head with the `4a2ca7f` baseline in one session:

| Measure | Baseline | Merged |
| --- | ---: | ---: |
| Warm time against CPython (geomean) | 1.276 | 1.203 |
| Cold time against CPython | 1.506 | 1.437 |
| Peak memory against the baseline | 1.000 | 0.960 |
| Instructions against CPython (quick build) | 1.318 | about 1.25 |

The warm time is 0.951 of the baseline's: `closures_decorators` 0.62,
`async_tree` 0.77, `coroutines` 0.81, `context_managers` 0.88,
`exceptions` 0.88, `logging_mix` 0.91, `nqueens` 0.92, `sudoku` 0.93.
CPython's own peak memory moves between sessions (the baseline measured
1.71 times it on October 20 and 1.79 on October 23), so memory is compared
with the baseline directly. #97 takes the 26 call micro-ops' geomean from
1.41 to 1.26 times CPython, and #94 a direct call about 88 instructions
lower (`go` 0.96).

Eight workloads beat CPython's warm time (`pickle_roundtrip` 0.57,
`json_roundtrip` 0.69, `decimal_telco` 0.71, `scimark` 0.72). The worst
are `context_managers` 2.11, `async_tree` 1.99, `stdlib_utils` 1.95,
`deepcopy` 1.93, `mini_interpreter` 1.65, `tomllib_loads` 1.61, and
`logging_mix` and `go` 1.57.

Commands: `tools/pybench/run.py --weavepy BIN` for time and memory; see
`tools/pybench/README.md`.

## Where the gap comes from

A callgrind sweep of all 33 workloads (one steady-state call each, a Linux
`quick` build of `4a2ca7f`) attributes WeavePy's instructions to functions.
In units of CPython's whole instruction count for the same workload, the
mean is 1.32, split as follows:

| Bucket | Share | Where it's large |
| --- | ---: | --- |
| Python calls and returns (activation binding, switches, frameless leaves) | 0.17 | `go` 0.47, `mini_interpreter` 0.47, `deepcopy` 0.46, `raytrace` 0.41, `closures_decorators` 0.41 |
| Compiled code itself (frame JIT, tier 2) | 0.14 | `go` 0.55, `raytrace` 0.38 |
| Container operations (subscripts, iteration, comparisons) | 0.12 | `nqueens`, `sudoku`, `unpack_sequence` 0.36 |
| Native libraries (regular expressions, SQLite, decimal, JSON) | 0.12 | |
| Reference counting | 0.10 | |
| Allocation | 0.09 | |
| Attribute and method lookup | 0.08 | `mini_interpreter` 0.27 |
| Core loop dispatch (code the JIT doesn't cover) | 0.07 | `stdlib_utils` 0.40, `class_creation` 0.27, `logging_mix` 0.20 |
| Generators and coroutines | 0.06 | `coroutines` 0.66, `generators_tree` 0.61, `nqueens` 0.27 |
| Cycle collector | 0.04 | `async_tree` 0.35 |
| Everything else, spread over hundreds of functions | 0.25 | |

The profile is flat: no function other than the core loop takes more than
4% of the suite. Two structural facts explain most of it:

- **A call costs about five times CPython's.** A direct call between two
  compiled functions retires about 480 instructions in its helper alone
  (`frame_jit::h_call_direct` on `go`, 27% of that workload), against about
  100 for CPython's whole call and return. The cost isn't in one place: the
  call binds a pooled `InlineAct`, writes about 15 of its fields, pushes it
  on the core loop's switch, enters the caller on the lazy spine's pending
  list, builds a 17-field `State` for the callee's native code, and on
  return checks, releases, parks, and restores all of that. Because
  activations are expensive, the VM grew parallel cheaper paths (frameless
  pure leaves, site leaves, constructor lanes, builtin lanes), each hot at
  once, which is what makes WeavePy's hot code footprint 2.8 times CPython's
  and its L1 instruction-cache misses five to seven times CPython's.
- **Compiled code calls helpers for most operations.** The frame JIT emits
  a call to an out-of-line helper for attribute loads and stores, method
  loads, subscripts, iteration, comparisons, and even reference-count
  increments (`h_clone`), so a compiled operation still costs a call and the
  helper's generic checks.

Memory has its own causes: the JIT costs about 2.5 MiB even for `-c pass`
(12.6 MiB against 10.1 MiB without it), an instance takes 128 bytes plus a
separately allocated block for its attribute values, and every container
slot is a 16-byte `Object`.

## Plan

Ranked by expected gain on the warm-time geomean. Each item is its own
branch and pull request.

1. **One cheap activation protocol.** Done for compiled callers and callees
   (see Done: direct calls on per-thread records). Left: route the core loop's
   inline calls through records, and delete the frameless-leaf machinery
   (`leaf_plan`, site leaves) once native callers (`sorted`'s keys) no longer
   need it.
2. **Generators and coroutines on the same records.** A resume links the
   generator's own record and a yield unlinks it. Expected: 3% to 4%;
   `coroutines`, `generators_tree`, `async_tree`, and `nqueens` 15% to 30%.
3. **In-line JIT code for the hottest helper operations.** Reference-count
   updates, attribute loads and stores by class version and slot, method
   loads, integer and float comparisons that branch, and list, tuple, and
   dict subscripts. Expected: about 5%.
4. **Instance layout.** Store attribute values in the instance's own
   allocation and shrink `PyInstance`. Expected: 2% to 3% time, 5% to 10%
   peak memory on object-heavy workloads.
5. **Memory.** The JIT's fixed cost, code-object size, and the collector's
   per-object bookkeeping. Target: peak memory under 1.4 times CPython's.
6. **The cycle collector.** `async_tree` spends a quarter of its time in
   young collections.
7. **Core loop dispatch** for code the JIT doesn't cover (`stdlib_utils`,
   `logging_mix`, `class_creation`).

## Done

- **Container operators, iteration adapters, and class method sites**
  (PR #112, November 17). Ratios are instructions, WeavePy's over
  CPython's; cycles where noted.
  - A `BINARY_OP` that built a heap value on the generic path didn't mark
    its site, so compiled code took the numbers' helper and left at the
    next instruction (`d1 | d2`, `k & s`, `b * 3`). The site is marked
    now, and compiled code serves dict union, `bytes` repetition and
    `bytes % args` natively. `plain_compare` answers two exact dicts' `==`
    (1,135 cycles to 215, CPython 160), two sets' comparisons (1,444 to
    710, against 400) and a keys view against a set (1,083 to 753,
    against 542) when no key or value can run Python.
  - `zip` replaced its result tuple whenever it built one, so `for t in
    zip(xs, ys)`, which still holds the last tuple, never reused one; it
    keeps the tuple before as a spare now, indexes tuple and list cursors
    directly, and stops in compiled code when its release frees nothing
    that could finalize: a ten-item `for t in zip(t, t)` 3,878 cycles to
    2,460 (1,770), three sources unpacked 5,366 to 3,788 (1,917).
    `list(islice(lst, 10))` takes the slice at once (7,879 instructions to
    4,620, against 3,679), a collecting consumer takes a `yield from` over
    a sequence in one run (12,506 to 8,171, against 5,490), and
    `dict(zip(ks, gen))` takes its pairs straight from the sources
    (16,066 to 11,355, against 6,247).
  - A method load on a user class receiver resolved `C.s(x)` and
    `C.make()` through the type lanes every time: the site remembers a
    class's plain function, static or class method now, keyed by the
    class's and its metaclass's versions, a metaclass method of the same
    name being a non-data descriptor the class overrides (`C.s(1)` 919 to
    297, against 678; `Color(1)` 5,491 to 3,917, against 2,672).
    `object.__setattr__` stores into a plain instance natively, which a
    frozen dataclass's `__init__` calls per field (`Key(i, "x")` 5,135 to
    3,956, against 3,392), and the current interpreter, which 248 builtin
    sites look up, is one thread-local load.
  - A frameless call of a pure leaf with keyword-only parameters cached no
    call shape, so the frame JIT never knew the callee: `fkw(i)` for `def
    fkw(a, b=2, *, c=3)` 901 to 356 (677). `None` and `bool` keys take the
    native dict probe (argparse's `registry[None] = cls`), a list's
    unit-step slice assignment splices in place, the type cache compares
    names up to 32 bytes in line (17-byte dunders went to `memcmp`), and
    tier 2 stops analyzing code from its back edges once it has handed the
    code to the frame JIT (argparse's `_parse_known_args` was analyzed
    ten times, twice each).
  - Later the same day. `decimal` keeps the context it found last under a
    `contextvars` generation, which every change of the current context
    and every mapping write moves (unique across threads): `D1 * D2` 1,466
    to 1,306 (1,028), and `decimal_telco` in the suite 1.17 to 1.07.
    Exited threads leave their type cache and literal-string cache to the
    next threads instead of zeroing and dropping them (a thread's start
    and join 728,556 to 523,657, against 182,851). A named tuple's field
    read off a local answers from its site's stamp first (two reads 1,076
    to 382, against 821). `MAP_ADD` and `SET_ADD` have their own helpers,
    as `LIST_APPEND` had, and the three read a local's value in place
    (`{x: x for x in t}` 6,803 to 5,994; `{x for x in t}` 5,842 to
    4,659). Keyword dicts and dict literals insert keys whose hashes
    differ pairwise without probing, and every container compiled code or
    the core loop builds defers its collector tracking without scanning
    its elements (a collection promotes the deferred ones that can anchor
    a cycle first): `{'a': i, 'b': 2}` 1,331 to 1,119 (937). `bytes.strip`
    tests membership through a table, and `dict(zip(ks, gen))` takes its
    pairs straight from the sources. Tier 2 gives up OSR entries that
    average fewer than 16 iterations (the floor was 8): `difflib`'s
    `find_longest_match` entered its inner loop about nine times a pass,
    paying a hand-off and a frame rebuild each time while the frame JIT,
    which had left the code to tier 2, kept its outer loop interpreted;
    `SequenceMatcher(...).ratio()` ran 10,265,084 instructions to
    4,195,398 (CPython 4,487,196).
  - That evening. Compiled code stores into an `OrderedDict` through the
    leaf half of its own `__setitem__`, which the class caches under its
    attribute version, instead of the general store: `od[k] = v` in a
    tier-2 loop 1,325 to 897 (701), in a called function 1,178 to 947
    (996). The frame JIT's direct call of a built-in subclass instance's
    native method takes small int arguments (`od.move_to_end(5)` 786 to
    492, against 434). A method site remembers a callable an instance holds
    in a materialized dict, by position and name, as it did for a split one:
    a `threading.Condition` over a lock with `_release_save` assigns its
    names out of the class's order, so `self._is_owned()` took the full
    method load (`notify()` 2,427 to 1,751, against 1,057). Reading a native
    method off such an instance (`self._lock.__exit__`, to call with
    `*args`) answers from the site's cached builtin before three slow
    paths, and the leaf registry remembers its last hit: `with cond:` 4,312
    to 3,124 (2,415), a `Queue` put and get 16,368 to 14,016 (11,764).
    `test_set` failed about once in 40 runs: a set mutated from an
    element's `__eq__` while another operation held it queued the mutation
    by address alone, so a later set at the same address replayed a stale
    `clear()` on its next `add`. The queue now holds a weak handle and drops
    a dead set's ops. `re.match(compiled, s)` went through `re._compile`,
    which raises and catches a `KeyError` before handing a compiled pattern
    back; the native cache front now returns it (16,572 to 1,703, against
    7,626; `ConfigParser.write` 3.46 M to 1.60 M, against 1.94 M). A method
    site keeps a native stream's method for its kind (three `StringIO`
    writes and a `getvalue()` 8,450 to 7,737, against 4,663), and a subclass
    of `str`, `int`, `float`, `tuple`, `bytes` or `frozenset` that keeps its
    base's `__new__` wraps an argument of the base's exact type directly
    (4,995 to 2,254, against 1,409).
  - Loops over opaque iterators. Tier 2 stepped a set through its fully
    general iterator step and dict keys after that step's setup; it now
    steps list, tuple, range, set and dict iterators in place for any lane
    (10 set items 6,691 to 3,188, against 1,978; 10 keys 5,498 to 4,553,
    against 1,976). `for a, b in pairs` reads each pair where it sits (4,821
    to 3,069, against 1,657), `enumerate` over a list or tuple reads its
    pairs in place in both JITs (a tier-2 `i * x` sum 7,565 to 4,293,
    against 6,342), and an exhausted `reversed(xs)` leaves compiled code's
    loop in place instead of through the interpreter (3,891 to 2,192,
    against 2,230). The frame JIT runs these loops for less than tier 2
    still does, but handing tier 2's code with such loops to it cost
    `pyaes` 2.6 times its instructions, `deque_ops` 1.6 and `richards` 1.5:
    their int work wins back more than the iterator steps cost.
  - Container methods. A frozenset of atomic values isn't registered with
    the collector (it can't change, so it can never close a cycle;
    `gc.is_tracked` registers it on asking): `frozenset((1, 2, 3))` 2,181
    to 1,446 (1,432). `dict.update` from a plain dict whose keys run no
    code, `dict.copy`, and `set.add` and `set.update` of natively hashed
    values have leaf halves, which call sites run in place instead of
    through the general call (`set.update` also cloned the whole set as a
    snapshot on every call): `x = {}; x.update(sd)` 2,237 to 1,771 (1,500),
    `x = set(); x.update(t)` 3,598 to 1,978 (1,700).
  - Strings and collection. `str.partition` and `rpartition` return the
    separator and an unsplit string themselves, as CPython does, and build
    their pieces from slices; `splitlines` and `split` scan short ASCII
    strings by byte; one-character pieces are the shared strings
    (`partition` 1,266 to 838, against 987; `splitlines` 1,574 to 1,215,
    against 997). `list(enumerate(xs))` over a list or tuple builds its
    pairs at once (6,843 to 4,853, against 4,521). `min`, `max`, `sorted`
    and `list.sort` call a leaf builtin key's body directly and read a
    built-in value's length natively for `key=len` (`min(l, key=abs)` 5,515
    to 3,587, against 3,573; `sorted(w, key=len)` 6,715 to 5,767, against
    4,510), and `hex`, `oct` and `bin` of a machine int format in a stack
    buffer (1,354 to 793, against 786).
  - Leaks found on the way. A cycle through a list or dict that a builtin
    built was never collected when the builtin didn't register it: list
    slices and starred targets in the core loop, `list.copy()`, `dir()`,
    `json.loads`, `re.findall`, `dict.fromkeys`, the generic `dict | dict`,
    `+` and `*` of lists, and every binder's `**kwargs` dict. They now
    defer their tracking as other built containers do (`json_bench` pays
    4% for it). A `**kwargs` dict that its code only ever feeds to a `**`
    spread (a decorator's wrapper) can't outlive its call and skips the
    registration; one that may escape pays about 170 instructions.
  - Builtin subclasses and getters. A compiled call site settled on a
    container's or string's method declined an instance of a subclass (a
    `Counter`, an `OrderedDict`, a `class L(list)`) and sent it through
    the general call, which found the method's receiver shim, checked the
    receiver and unwrapped it. The site now runs its kernel on the
    instance's native payload (a dict view keeps the instance), and
    `len()` and `in` read the payload when the class keeps the base's own
    `__len__` or `__contains__`: `d.get(k)` 1,990 to 432 (CPython 671), a
    list subclass's `append` and `pop` 3,521 to 652 (767), `len(d)` 2,014
    to 400 (359), `k in d` 1,666 to 319 (573), `d.items()` 1,801 to 861
    (880). A site settled on `itemgetter`'s or `attrgetter`'s native
    `__call__` takes the instance itself, which it had passed to the
    general call to rewrite: `ig(t)` 737 to 477 (484). A differential
    sweep against CPython found `round(True)` returning `True` and
    `float.hex` and `int.bit_length` accepting an argument.
  - Bytes and binary files. A sized read of a buffered binary file made
    one `read(2)` per call into a vector, then copied that into the
    `bytes` object; a read of less than half a buffer is now served from
    the stream's read-ahead, which one `read(2)` of a buffer's worth fills
    (CPython's `BufferedReader` does the same, and line reads already
    shared it), and a larger read lands in the result's own storage. A
    read to the end of a regular file is sized by `fstat` and read into
    the result directly instead of through 64 KiB chunks and two copies,
    a write of at least a buffer's worth with nothing staged goes to the
    descriptor without passing through the write buffer, and `bytes * n`
    builds in the result's storage (a fill for one byte). Reading 4 MB in
    8 KiB chunks went from 5.9 million instructions to 3.6 million
    (CPython 1.7 million), reading it whole from 12.8 to 4.4 (1.5),
    writing it from 8.6 to 4.2 (4.2), and `b"x" * 4_000_000` from 9.4 to
    4.7 (1.0). The rest of the last two was page faults: mimalloc maps
    blocks over 2 MiB from the OS and unmaps them when freed (see
    `alloc.rs`), where macOS's allocator keeps a freed large block for
    reuse, so each round faulted its 4 MB in again. The allocator now
    keeps up to four such blocks (32 MiB each, 64 MiB in all) for an
    allocation of about their size, freeing any idle past the purge delay
    at the runtime's memory ticks. In wall time, `b"x" * 4_000_000` went
    from 1.9 ms to 0.08 (CPython 0.33), a 4 MB whole-file read from 2.3 to
    0.22 (0.52), and `bytearray(4_000_000)` from 1.4 to 0.08 (0.31), with
    the suite's peak RSS unchanged. `[0] * 1_000_000` also copied each
    item through an iterator: a unit of values without a reference count
    now copies bitwise, doubling (58 million instructions to 5.1, against
    13.2; 10.3 ms to 1.3, against 1.3). `bytes.split()` and `bytes.hex()`
    without options build their pieces and digits directly (5,284 to
    3,546 against 3,386, and 2,197 to 1,377 against 1,185).
  - Loops calling a function held in a local. Tier 2 compiled such a loop
    and called the function through its generic call helper, about 800
    instructions more a call than the frame JIT's direct entry: `f(1, 2,
    3)` of a local `f` ran 932 instructions an iteration under tier 2 and
    114 with it off (CPython 515). The analysis now records which of a
    loop's dynamic calls have a Python callee, and a loop whose typed
    arithmetic and guarded calls don't repay them (24 typed operations,
    or one guarded call, for each) is left to the frame JIT: 932 to 198.
    A float-heavy loop with such a call stays in tier 2, which saves it
    about 30 instructions a float operation. Fixtures, suite and battery
    are flat. A call of a global function tier 2 can't compile (one with
    keyword-only parameters, `*args` or `**kwargs`) took the same generic
    path; the analysis now recognizes those too, by the `LOAD_GLOBAL`
    ahead of the call's self-or-null slot (`fkw(i, c=4)` 1,115 to 350,
    against 697). Only callees of at most 64 instructions count: the
    first version of the rule also turned away `nbody`'s driver loop,
    whose callee is a long function tier 2 compiles itself (+37%).
    Tier 2 now compiles functions with keyword-only parameters too: they
    are locals the caller's binding fills before the body runs, so the
    analysis seeds and guards them like the positional ones. A loop in
    `def f(n, *, scale=2, off=1)` ran under the frame JIT at 67 ms for
    twenty calls of 200,000 steps (plus a float loop of the same shape)
    and runs at 36 ms in tier 2 (CPython 351). Direct native calls still
    take only positional callees.
  - Helpers that call helpers. A loop calling a short global function
    that calls another (`g_mid(t)` with `return g_leaf(x)`) ran 1,045
    instructions an iteration (CPython 932): tier 2 took the loop and
    called `g_mid` through the frameless evaluator, which interpreted
    both bodies. The analysis now asks, for each guarded call of a
    global, whether its callee would run that way (a short loop-free
    function tier 2 hasn't compiled as a scalar leaf and that isn't one
    of the evaluator's tiny shapes), and the call-bound rule counts such
    calls as it counts dynamic ones. The frame JIT then took the loop,
    but lowered only `g_mid` in line: `g_leaf` had run only nested in
    `g_mid`'s frameless evaluations, which counted nothing toward its
    warmth, and its call went through the inlined body's call helper
    (377 instructions). A callee of a callee lowered in line now counts
    as warm once the evaluator has built its plan (a counter in the
    evaluator's in-place call path instead cost `call_overhead` 10% of
    its cycles at the same instruction count). The chain runs at 342
    (a closure chain 833 to 358), `g_two` with a branch 651 to 252, and a
    float loop around a tiny callee keeps tier 2's 155. Code whose
    loops have run but that tier 2 still holds nothing for (`argparse`'s
    `_get_values`, whose comprehensions it only ever left cold) went on
    waiting for tier 2 for good; the frame JIT now takes it after 16
    such triggers. The battery runs 0.6% fewer instructions (`email`,
    `traceback` and generator cases 5%); fixtures are flat.
  - Constructors. A sweep of 45 common constructions against CPython
    found builtin types two to four times slower to build: their calls
    went through the type call, the instance plan and `__new__`/`__init__`
    dispatch even when they only make an object. A builtin type now
    carries a pure constructor for the arguments that run no Python code
    (the pure arms `builtin_ctor_pure` already had, one per type, so a
    type without one misses at a load instead of after twenty
    comparisons): `object()` 2,314 to 815 instructions (CPython 727),
    `threading.Lock()` 2,797 to 1,547 (965), `io.BytesIO()` 3,875 to 2,015
    (972), `io.StringIO()` 4,014 to 2,124 (2,028), `complex(1, 2)` 3,115 to
    724 (1,525), `memoryview(b)` 2,816 to 1,189 (1,523).
    `threading.RLock()` forwarded an empty `*args, **kwargs` to the native
    lock: 8,398 to 3,032. Still slow: `array.array` (a pure-Python module,
    9.6 times CPython), and classes partly in Python (`defaultdict(list)`
    2.9, `OrderedDict()` 4.6, `functools.partial` 2.9, `itemgetter` 2.8).
    `os.scandir` and `os.listdir` validate names as UTF-8 before the
    lossy decoder, which cost about 300 instructions a name.
    `OrderedDict()` returns from `__init__` when there's nothing to add
    (4,762 to 3,077, against 1,039).
  - Smaller single operations, from a sweep of 80 common statements.
    `sum(d.values())` and `sum(d.keys())` read the dict in place (3,734 to
    1,548 for three items, against 1,678). The pure `zip` steps, which
    only produce an item when every source has one, take strict zips too,
    as the end where `strict=` is checked stays the general step's (a
    `for a, b in zip(x, y, strict=True)` loop over five items 16,909 to
    7,255, against 4,973). `del xs[a:b]` of a unit step drains by its
    bounds instead of building every index, and compiled code deletes
    such a run itself when its items release without running code
    (`L.extend(x); del L[-5:]` 2,873 to 1,460, against 1,399); the items
    now release last first, as CPython's do. Finished, joined threads
    leave the runtime's thread registry, which every reap scanned in full
    (thread start and join 663k to 545k instructions over a thousand
    threads, still 3.2 times CPython's).
  - A second sweep, of 104 statements over the standard library's
    smaller types and builtins. Complex arithmetic left compiled code for
    the core loop's operator dispatch each time; the frame JIT's
    binary-operation helper now computes `+ - * /` of an exact `complex`
    with a number itself (`c1 * c2` 2,008 instructions to 584, against
    540). `setattr(obj, name, v)` of a plain instance is a leaf builtin
    that stores into the instance dictionary as the generic path does,
    the name interned (1,953 to 1,211, against 699). `functools.reduce`
    joins the builtins compiled code and the core loop run in place
    instead of leaving for the full call path (`reduce(operator.add,
    xs)` 4,641 to 1,916, against 2,033). `sorted(d)` reads a dict's keys
    directly rather than through an iterator (4,121 to 2,160);
    `{**d}` and `f(**kw)` copy the source's table into the empty target
    whole; `str.center`, `ljust`, `rjust` and `zfill` build in one
    allocation and return an exact `str` that needs no padding as itself
    (`center` 2,208 to 868, against 923); `bytes.join` of a list or tuple
    of `bytes` reads the parts in place (3,153 to 2,316); and
    `struct.unpack` of `bytes` skips the buffer adapter (2,536 to 2,074).
    `itertools.accumulate` and `product` stay 2.4 and 2.0 times CPython's:
    their iterator steps spread over a dozen helpers. Container methods
    without an in-place lane paid the method-call protocol, about 250
    instructions around a cheap body: `dict.copy` and `set.copy` now run
    as opaque bodies compiled code calls directly, `dict.pop` of a `str`
    or `int` key is a leaf (778 to 588, against 542), and `list.remove`
    has a kernel when the items up to the match compare natively and the
    removed one releases without running code (2,005 to 1,329, against
    1,289; the full path scans the same way first). `dict.pop()` and
    `dict.copy(1)` now raise CPython's messages.
  - Keyword calls. Compiled code constructing a class with keywords
    (`Parameter(name, kind, default=d)`) worked out the keywords'
    permutation onto `__init__`'s parameters, comparing every name, on
    each call (about 330 instructions); a per-thread memo keyed by the
    function, its code, the names tuple and the argument count keeps it,
    asking afresh for a function whose defaults may have been reassigned.
    The keyword binder also reads keyword-only defaults by position when
    they line up with the parameters, as positional calls already did.
    `P("a", 1, default=i)` with two keyword-only parameters 3,294
    instructions to 2,838 (CPython 3,365).
  - User-class protocols, from a third sweep of 83 statements. `bool(x)`
    of an instance took the type call's dispatch and several method
    lookups (a plain instance 3,933 instructions to CPython's 422): it is
    the truth test now, the in-place `__bool__`/`__len__` evaluation
    first and `PyObject_IsTrue`'s protocol after (465; through a Python
    `__len__` 4,534 to 1,398). A missing attribute that a pure-leaf
    `__getattr__` answers ran it as an activation behind a cascade of
    lanes that each missed; compiled code and the core loop now evaluate
    it frameless first (3,869 to 1,319, against 1,010). Frameless
    evaluation also runs `x in c` and `not in` over a native container
    (anything that could run code declines), so a `__contains__` that
    tests its own list evaluates in place: `2 in box` 3,759 to 1,047
    (1,026). `__bool__ = None` now raises CPython's "cannot be interpreted
    as a boolean". `int(text, base)` of plain digits is the pure
    constructor's (`int('ff', 16)` 2,503 to 814, against 986), and
    `"".join(reversed(s))` reads the string's characters into the
    snapshot directly and joins the rest of it at once (10,403 to 7,664,
    against 4,362); `str.join`'s error for a non-`str` item now names its
    index, as CPython's does. `list(obj)` of an instance whose `__iter__`
    returns `iter(self.items)` ran `__len__` (the length hint) and
    `__iter__` as full calls and stepped the iterator one item at a time;
    both now evaluate as pure leaves when they can (`iter()` joins the
    builtins a frameless evaluation may call: it mutates nothing), and a
    list's or tuple's iterator drains at once (8,138 instructions to
    5,073, against 2,736). An `__iter__` that returns a list or another
    non-iterator now raises CPython's `TypeError` on every path; a `for`
    loop used to iterate it. Each loop over a dict registered its
    iterator's mutation watch in a thread-local hash map and removed it
    after (about 200 instructions a loop); the first eight watched dicts
    now sit in a vector scanned in place, the map holding any beyond
    (`[k for k in d]` of three keys 2,541 to 2,410 under callgrind).
    `min(xs, key=len)` ran `len` through the general call for each item,
    the key path taking only some of the leaf builtins' kinds; it takes
    every kind now, and compares machine-int keys directly (5,756 to
    3,929, against 3,864). `format(x, 'g')` computed `str(x)`, a shortest
    repr nothing used, before parsing the spec, then formatted the fixed
    form a second time after the scientific one: a plain `g`, `G` or
    `.Ng` spec of a float now goes straight to the general format, which
    lays the fixed form out from the scientific digits (rounded at the
    same place), and `format()` of an exact `float`, `int` or `str` is a
    leaf builtin (5,272 to 3,874, against 2,417). A non-`str` spec raises
    CPython's message. `list(zip(a, b, c))` over lists and tuples stepped
    the zip one tuple at a time through the pure steps; it drains in one
    pass now, then takes the end step CPython's does (one more item from
    each source before the first exhausted one), so the sources are left
    exactly as stepping leaves them (9,056 to 6,069, against 4,556).
  - A fifth sweep (74 statements over I/O buffers, dates, regular
    expressions, `itertools` and `functools` variants). `date.fromisoformat`
    was the pure-Python parse (14,759 instructions to CPython's 1,513); the
    exact class's `YYYY-MM-DD` and `YYYYMMDD` now parse natively beside
    `datetime.fromisoformat`'s, every other spelling and every error the
    Python method's (1,056). `math.fsum` and `math.dist` stepped their
    argument through the interpreter's iterator, publishing the
    interpreter for each item; a list or tuple of floats and ints is read
    in place (7,043 to 2,850, against 1,590), and their `TypeError` now
    reads as CPython's. `str.maketrans` joins the builtins run in place
    (7,615 to 5,968), and `sum(reversed(xs))` of ints adds the rest of the
    reversed snapshot at once (3,558 to 2,286, against 1,755). A `for`
    loop over a Python iterator class ran its `__next__` as a full
    activation through the general step for every item, compiled code
    having no lane for it (440 instructions an item to CPython's 136): a
    `__next__` that evaluates as a pure or effect leaf (`self.i += 1;
    return x`, its stores committed at the return) now runs frameless from
    compiled loops and from the native consumers (`list`, `sum`), its
    `raise StopIteration` still the full path's (248 an item; `list(it)`
    of ten items 3,279 to 2,738). The core loop's `FOR_ITER` takes the
    same shortcut, so a cold loop over one runs 282 an item instead of
    532.
  - A native class method read through a class (`dict.fromkeys`,
    `itertools.chain.from_iterable`, which `itertools` installs over the
    Python one) resolved through every frame JIT read lane before the
    general one bound it, about 3,000 instructions a read to CPython's
    700. The site's class memo now holds the descriptor and binds a fresh
    method at each read, as `classmethod.__get__` does, and a native
    static method's function (`str.maketrans`) is memoized as a builtin
    is (645 instructions, 0.93 of CPython's). `dict.fromkeys` of an ASCII
    string, a dict, or a set builds in place as a list's keys do (6,821
    to 1,582, against 2,352).
  - `islice` steps its source in place when the source is a plain list
    or tuple cursor, but a `chain` source always took the general step,
    about 480 instructions an item through both adapters. A `chain` whose
    current source is a cursor with an item left, or whose next source is
    a list or tuple with items (the spent cursor's release freeing
    nothing), now steps in place for one-source adapters, so
    `list(islice(chain(xs, xs), 4))` runs 10,011 instructions instead of
    13,365 (CPython 4,837).
  - A Python descriptor with `__get__` but no `__set__` or `__delete__`
    (a non-data descriptor, `functools.cached_property` among them) left
    every read through its instances to the full path, since the
    instance's own entry may shadow it: a read that ran its `__get__`
    took 5,235 instructions to CPython's 924, and one that found the
    cached value 936 to 409. The class attribute cache now records such a
    descriptor beside the data descriptors, the instance's own entry
    answers ahead of it in the in-place lanes, and on a certain miss its
    `__get__` runs through the data descriptors' call lane (1,002 and
    395 instructions; a fresh object's first `cached_property` read
    11,087 to 5,952, against 3,899).
  - `itertools.starmap` had no in-place step, so each item took the
    general one (about 2,000 instructions). Over a list or tuple of
    tuples with a callback that runs as a pure leaf it now steps as
    `map` does: `list(starmap(operator.add, pairs))` of eight pairs
    18,403 to 8,135 (CPython 4,572).
  - `dict(**d)` copied the keyword mapping the call had just built,
    passing each key through a Rust string on the way. That mapping is
    held by nothing else, so with all its keys exact strings it is now
    the new dict (5,948 instructions to 2,367, against 2,443). An exact
    string's `template.format(**d)` likewise formats from that mapping as
    `format_map` does, in place, when its values render plainly (8,523 to
    7,013, against 3,943); every error stays the general call's.
  - `getattr(obj, name)` with no default declined its in-place lane for
    every built-in receiver, so `getattr(s, 'upper')()` took the full
    call (3,013 instructions to CPython's 1,291). A string's or
    container's method now binds in place as the attribute load binds it
    (1,589).
  - `member in SomeEnum` bound `EnumType.__contains__` to the class and
    called the bound method generically; a metaclass's plain-function
    `__contains__` is now called with the class directly, through the
    dunder lane that evaluates pure leaves in place (4,455 instructions to
    2,718, against 1,141).
  - Python 3.14's `heapq.nsmallest` and `nlargest` call the new max-heap
    accelerators (`heapify_max`, `heapreplace_max`), which the native
    body lane didn't list, so every call asked twice whether it could
    take one and then went through the full call. They join `heappush`
    and the rest, and a call site remembers a leaf builtin called
    unbound the first time (`heapq.nsmallest(2, xs)` 27,568 instructions
    to 18,258, against 11,260).
  - A crash fixed on the way, present since before this PR:
    `test_statistics.TestKDE` segfaulted in most runs outside the gate.
    `statistics.kde`'s cumulative `cdf` runs `sum(W(...) for x_i in
    supported)` from compiled callers; the generator's call of `W` put
    its frame on the pending list before the lazily running callers
    (`p_expected`, `cdf`) registered theirs above it. When `W` returned
    the generator's entry wasn't on top and stayed behind, naming an
    activation gone from the native stack, and a later flush wrote
    through it (found with memcheck on a system-allocator build). An
    entry now leaves the list from wherever it sits.
  - `BytesIO.write` had an in-place half only for buffered file writers,
    so every write to a `BytesIO` took the full native body (1,464
    instructions to CPython's 545); a write at the stream's end with
    nothing exported now appends in place (850). `getvalue()` of an open
    `BytesIO` or `StringIO` gets a leaf half too (1,097 to 922).
  - `OrderedDict` is a Python class over a native order dict that starts
    on the first store. The store's leaf half declined while there was
    none, so every fresh `OrderedDict`'s first store took the full path;
    it now starts the order in place (three stores into a fresh one
    12,212 instructions to 7,246, against 2,956). Construction from an
    iterable unpacks an exact 2-tuple directly, the other shapes still
    stepping as CPython's `odict` does for its errors (from a generator of
    five pairs 47,414 to 36,109, against 10,146). `list(od)` of an exact
    `OrderedDict` called its `len` and its `__iter__` through the generic
    protocol and stepped the order's iterator; it takes the order's keys
    at once now (8,647 to 3,392, against 2,437), and `list(od.items())`
    and the other views take their entries likewise where every key looks
    up natively (14,502 to 6,980, against 4,469).
  - `obj.__dict__` reached the reader that answers it from the site's
    memo only after a dozen other lanes (properties, class values,
    published dicts) declined; a site that has read the managed dict
    for the instance's class at its version now reads it first (811
    instructions to 255 in the container). `for k in d` over a plain dict
    steps its keys directly once the iterator's watch is set, without
    the views' and `OrderedDict`'s checks (20 keys 5,167 to 4,341).
  - `SomeEnum(value)` ran `EnumType.__call__` and `Enum.__new__` in
    Python for every lookup (`inspect.Parameter` converts its kind that
    way, `re` its flags): 5,642 instructions for `Color(1)` to CPython's
    2,659. Where a class's metaclass `__call__` and its `__new__` are
    `enum`'s own and it has members, a member of the class comes back as
    it is, and a value that hashes natively is looked up in
    `_value2member_map_` (the verdict and the maps remembered under the
    class's and metaclass's versions); anything else is the Python
    call's (`Color(1)` 1,530, `Color(member)` 960 to 2,521).
  - A dataclass's `__eq__`, evaluated in place, read `other.__class__`
    and `self.__class__` through the general instance-attribute
    resolution each time; the in-place read answers `__class__` first
    where `object`'s descriptor does (`dc == dc2` 2,362 instructions to
    1,944 in the container).
  - `itertools.takewhile`, `dropwhile` and `filterfalse` had no in-place
    step; over a list or tuple cursor with a predicate that runs as a
    pure leaf they step as `filter` does, `takewhile` consuming the item
    that stops it as CPython's does (`list(takewhile(lambda x: x < 3,
    xs))` 8,673 instructions to 6,181 in the container).
  - A compiled `for i, x in enumerate(xs)` stepped its pairs in place
    but took its end through the general step, which in a generator
    expression materialized the generator's frame shell and finished the
    run in the general loop, once per generator. The end of a list or
    tuple cursor now retires the iterator in place as those cursors'
    ends do, detaching from the list where nothing its release frees
    could finalize (`sum(i * v for i, v in enumerate(xs))` of five
    items 8,697 instructions to 6,226 in the container). The core loop's
    `enumerate` arm ends in place the same way (`_strptime`'s loop).
  - The battery's slow-step census (`WEAVEPY_BURST_STATS=1` over every
    case) showed slices of `bytearray`s and of `str` subclasses (`re`'s
    `_plain_slice` over `email`'s header tokens) taking the full step at
    every call. The core loop's slice arms take a `bytearray` (a new
    one), and a `str`, `list` or `tuple` subclass keeping its base's
    `__getitem__` (the base's exact slice, as CPython's). `str.encode`'s
    leaf half reads a `str` subclass's text too (`email.utils`'s
    `_has_surrogates` over header values), and the core loop's
    `GET_ITER` iterates a `list` or `tuple` subclass's payload when its
    class inherits the base's `__iter__`, as compiled code already did
    (`email`'s token lists). `os.stat`, `lstat`, `fspath`, `getcwd`,
    `access`, `listdir` and `locale.setlocale` join the native-body lane
    (through the interpreter's call, for a path-like's `__fspath__`), so
    a call no longer takes the full step and its frame shell
    (`os.path.exists(p)` about 4,000 instructions fewer, 1.34 to 1.12 of
    CPython's; `locale.getlocale()` 1.24 to 1.05). So do `fsdecode`,
    `fsencode` and `dir`, the hash constructors and `zlib`'s functions,
    `sys.audit`, `weakref`'s dead-entry callback, `json`'s encoder
    constructor and the import system's module locks, the rest of the
    census's builtin calls (`hashlib_zlib` 1% fewer instructions,
    `file_small_open_close` 2%, `os_stat_exists` 12%). `with open(p) as
    f` loaded the file's `__enter__` and `__exit__` through the full step;
    `LOAD_SPECIAL` takes a native file's own methods in place (another
    1.5% of `file_small_open_close`). A function-level `import m` or
    `from m import x` of an imported module, in place in compiled code
    already, is the core loop's helper's too, for interpreted callers
    (`shlex.__init__`'s imports at every construction).
  - A loop over a Python iterator class whose `__next__` isn't a leaf
    (`email.feedparser`'s `BufferedSubFile`) took the full step for
    every item, compiled code exiting to the core loop to take it. The
    `FOR_ITER` lane calls such a `__next__` with the activation waiting
    on the pending list, its `StopIteration` the loop's end, and compiled
    code takes the lane in place (`Parser().parsestr(msg)` 8% fewer
    instructions).
  - Tier 2's item store into an exact dict went through the generic
    store and rechecked every guard afterward, where its item read had a
    leaf path; a store by a key that hashes and compares natively now
    goes straight into the dict (`d[k] += 1` in a compiled loop 1,276
    instructions to 1,024, against 743).
  - `defaultdict` construction and misses ran its native `__init__` and
    `__missing__` through the generic paths: `defaultdict()` 4,817
    instructions to CPython's 1,484, a miss 6,888 to 2,105. The exact
    class's plain calls build the instance in place through its own
    constructor hook, which the native-constructor lane now consults for
    Python classes too, and compiled code's item read stores and returns
    a miss's value where the factory is a common builtin type, as
    `__missing__` does (1,972 and 2,720; `defaultdict(list)` with one
    miss 11,452 to 4,034, against 3,192). `OrderedDict()` of the exact
    class, whose `__init__` does nothing without arguments, builds through
    the same hook (2,983 to 1,636, against 1,049), and so does
    `functools.partial(func, *args)` over a callable that isn't itself a
    partial, laid out as its native `__new__` lays it (4,837 to 2,317,
    against 1,801), and `deque()` and `deque(xs)` of a list or tuple, laid
    out as its `__init__` lays it (3,713 to 1,960 and 5,694 to 2,326,
    against 2,283 and 4,228).
  - `email`'s header parsing ran three of its common steps through the
    full handler on every call. A compiled pattern's `findall` declined a
    str subclass's instance (the parser's tokens), so `_validate_xtext`
    cost 43,662 instructions to CPython's 2,945; `findall` and `split`
    now read the instance as its string and return exact strs, as
    CPython's slices do (2,671). `super().value` of a property built the
    super proxy each time; the getter now runs as an inline activation in
    the core loop and as a direct call from compiled code, its site
    remembering the property for the receiver's class (6,885 to 2,106,
    against 1,201). The core loop's subscript arm had slice cases for
    `bytearray`s and str, list and tuple subclasses that its own type
    check never let through, so `token[:]` took the slow step (2,895 to
    1,718, against 831). Setting a `From` header on a new message went
    from 1,092,000 instructions to 941,000 (CPython 553,000).
  - A getter like `return list(self.defects)` stopped evaluating in place
    once its leaf plan compiled: the compiled plan's call step lacked the
    interpreted plan's builtin-constructor case, so every call declined,
    and 64 declines in a row withdraw a function's leaf verdict for good.
    With the case added, the read costs 1,683 instructions instead of
    1,944 (CPython 1,089). Inside a generator's step, which can't call a
    getter that runs as an activation, the miss had also walked every
    other attribute read before declining; it now declines at once.
    Together, `sum((x.all_defects for x in xs), [])` over four items went
    from 36,700 instructions to 14,800 (CPython 7,700). `sum()` of lists
    extends the list it built after the first item instead of building a
    new one per item, as the intermediate totals are unobservable.
  - `os.walk` stepped its directory listing with `next(scandir_it)`
    through the general call; `next()` now steps a scandir iterator in
    place, and `os.scandir` takes the builtin lane (a warm walk of a
    42-entry tree from 764,000 instructions to 738,000, against 565,000).
    A walk's remaining time is mostly system calls.
  - Only about half of the linker order file's names still matched the
    binary's functions, so start-up on Linux touched 10.5 MB of code (the
    kernel maps 64 KiB around each page a fault touches) and peaked at
    17 MB against CPython's 9. Extending the order with callgrind
    profiles of start-up, import mixes, the bench fixtures and ten
    battery cases (`scripts/extend-order-file.py`) halves the resident
    code: peak RSS goes from 17.1 to 12.0 MB at start-up and from 23.6
    to 17.4 MB after importing `json`, `re` and `collections`, and
    start-up is about 3% faster. On macOS, which faults single pages,
    peak RSS drops 2-4%.
  - `inspect.signature` read a function's `__defaults__`,
    `__kwdefaults__` and `__code__`, and probed the names it lacks
    (`getattr(func, "__signature__", None)`, `hasattr(func,
    "__wrapped__")`), through the full attribute lookup. The fields now
    read in place, and a miss the full lookup found on a function that
    stores nothing under the name is remembered on the function type
    (`inspect.signature` of a one-parameter function from 105,600
    instructions to 87,100; `f.__defaults__, f.__kwdefaults__` from 4,870
    to 2,733, against 1,136).
  - Compiling a regular expression that isn't in the on-disk program
    cache cost about 2.7 million instructions per pattern, against
    CPython's 580,000. Three steps took the general paths every time:
    `int(c)` over the program's named opcode constants (an `int`
    subclass), `charmap[i] = 1` on the charset's `bytearray`, and
    iteration over the parser's `SubPattern`, which has `__getitem__` but
    no `__iter__`, so each item went through the sequence protocol's
    Python iterator and a Python `__getitem__` call. `int()` of an `int`
    subclass that keeps `int`'s `__int__` now answers in place, the core
    loop stores bytes into a `bytearray`, and `SubPattern` iterates its
    list (400 uncached patterns from 1,101 million instructions to 930
    million, against 233 million: the parser's two largest functions
    still run interpreted). A start-up also no longer calls `globals()`
    195 times in `posix`'s re-export loop (0.9% of its instructions).
  - Compiled code read a receiver that isn't a local (`p.x` of a global)
    through a slower helper than a local's: a `__slots__` member, a
    class's plain value through an instance, and a named tuple's field
    were each found only after the helper had tried the other kinds. The
    stack helper now checks the slot the site recorded and, first, the
    class value and field its local twin checks (a loop reading a global
    slotted instance's field from 520 instructions an iteration to 251,
    a class value from 390 to 302, a named tuple field from 699 to 288;
    CPython 282, 278 and 417). A `functools.partial` call found its
    fields by comparing their names on every call; it now remembers the
    slot layout as `deque`'s methods do (1,870 instructions a call to
    1,693, against 939).
  - A `for` loop over a generator first tries the generator's native
    step, which has no switch and so can't call Python code: a body that
    subscripts an object with a Python `__getitem__` (as
    `collections.abc.Sequence.__iter__` does, behind `x in path.parents`)
    stopped partway at every item and finished on the general path. A
    body whose steps keep stopping now skips them, and the loop resumes it
    through its switched path, which calls the method directly (one step
    in 256 retries). A five-item generator of that shape went from 33,800
    instructions to 19,500 (CPython 7,600) and `Path.relative_to` from
    337,000 to 303,000 (169,000); the lazy resume's own cost is most of
    what's left.
  - A struct sequence (`os.stat_result`, `time.struct_time`,
    `sys.version_info`, `os.terminal_size`) keeps its fields in its
    instance dict, but its class answers each name with a property whose
    getter is a native function, so `st.st_mode` was a descriptor call
    through the general attribute path. The attribute caches now treat
    those properties as the instance's own field, the fields' keys are the
    interned names compiled code holds, and the type rejects `del` of a
    field as CPython does ("readonly attribute"). A struct sequence
    compares with a tuple as its own tuple, without a method call. Reads
    went from about 2,100 instructions to 500-800 (CPython 270-390) and
    `sys.version_info >= (3, 8)` from 3,740 to 2,310 (700).
  - `shutil.get_terminal_size()`, which argparse's help formatter calls
    for every formatter it makes, cost 62,600 instructions against
    CPython's 29,500. Three of its steps left compiled code: the
    `os.environ` misses (`_Environ.__getitem__` subscripts a dict keyed by
    `bytes`, whose missing key only the interpreter raised), the
    `OSError` from `os.get_terminal_size()` (a builtin the core loop
    didn't call in place), and `os.terminal_size(fallback)`, which went
    through the general class call into the type's `__init__`. A missing
    `bytes` key now raises where the code catches it, the call runs in the
    core loop's lane, and a struct sequence built from a tuple or list of
    plain values is made directly (6,000 instructions to 3,640, against
    1,930). The call as a whole now costs 49,300.
  - Releasing containers. A dying dict dropped each key and value through
    a call to its drop glue, even an `int` key, and a list did the same for
    each item unless all of them were scalars; a tuple from the free list
    was refilled through checks a parked tuple can't fail. A dict now
    gives each entry up in line (a plain decrement for a value someone
    else still holds), a list does the same for items it doesn't own last
    (a dying one still goes through the nested release), and a pooled
    tuple's slots are written directly. `d.copy()` of a 100-entry dict
    with its release went from 8,270 instructions to 5,010 (CPython
    4,400), `dict(d)` of 20 entries from 3,080 to 2,500 (1,910),
    `list(t)` of 100 strings from 5,810 to 3,760 (4,490), and a loop over
    `enumerate` of ten items from 6,400 to 5,760 (4,120).
  - Dunder reads that took the full attribute lookup. A never-raised
    exception's `__traceback__`, `__cause__` and `__context__` are unset
    slots, which the slot reads in compiled code and the interpreter
    declined, so each read cost about 4,000 instructions (CPython 200);
    they now answer the slot descriptor's default. A bound method's
    `__self__`, `__func__`, `__name__`, `__qualname__` and `__doc__` read
    in place (1,690 instructions to 490 compiled, 1,750 to 615
    interpreted, against 530), and `cls.__qualname__` joins the per-site
    memo `__name__` has, now that assigning it moves the class's version
    (1,380 to 230, against 420; interpreted, the core loop reads a class's
    names directly, 1,700 to 1,080). `cls.__mro__` and `__bases__` still
    build a tuple per read (3.4 and 4 times CPython's cost) because
    keeping one on the class needs the collector to see it.
  - A class now keeps the tuples `__mro__` and `__bases__` read as, while
    its links stay the same (the collector visits and clears them with the
    MRO), so `C.__mro__ is C.__mro__` as in CPython and a read no longer
    allocates (1,480 instructions to 1,090 compiled, 1,100 to 760
    interpreted).
  - Native code calling back into Python. `max(xs, key=attrgetter("x"))`
    called the getter through the general call, a bound method for each
    item, where `sorted` already evaluated such keys in place; `min` and
    `max` now do too (25,750 instructions for ten items to 8,960, against
    5,350; `itemgetter` 18,500 to 4,870, against 3,970). A dict or set
    store of a key whose `__hash__` is Python (an `Enum` member, a frozen
    dataclass) left compiled code at every store, and every hash ran a
    reentrant call; a `__hash__` that evaluates as a pure leaf now runs in
    place, and compiled code stores the key with that hash when it meets
    the entry by identity or the slot is free (`x[Color.RED] = v` 3,780
    to 1,500, against 1,230; a ten-entry dict comprehension of such keys
    35,900 to 16,700, against 10,300).
  - `"%r" % x` sent every `%r` through the general conversion, which
    formats through a spec with alignment even for a bare `int`; an `int`,
    `bool`, `None` or `str` now renders in place (`"P(%r)" % 5` from 2,820
    instructions to 1,140, against 1,730). A container's repr found each
    item's Python `__repr__` by walking the class's MRO and called it as a
    bound method; it now calls the memoized function directly, and a
    pure-leaf `__hash__` is tried before the native kinds' checks
    (`repr(p)` of an instance whose `__repr__` is `"P(%r)" % self.x` from
    6,230 to 4,500, against 2,390; `set(xs)` of ten such keys from 22,500
    to 19,700, against 8,800).
  - `functools.cmp_to_key(f)` built a new class for every call (the
    pure-Python fallback's, which the native function forwarded to), so
    `sorted(xs, key=cmp_to_key(f))` of ten items cost 253,000 instructions
    against CPython's 18,000. It now returns a key factory of one shared
    class. And `self._cmp(a, b)` in that class's methods, a call of a
    function a `__slots__` member holds, left compiled code at every call:
    the method load now reads a laid-out slot member and remembers its
    position. The sort now costs 88,000 instructions; CPython's C key
    wrapper makes no Python calls but `f`'s, which the rest of the gap
    is.
  - Native modules that call back into Python (`bisect`'s `key`, about a
    hundred other call sites) went through `Interpreter::call_object`,
    the embedder's entry, which publishes the interpreter and activates
    its thread handles (cloning four of them) for every call. From a frame
    of the same interpreter both are in effect already, so the call goes
    straight on (`bisect_left` with a `key` over a 34-item list from
    8,090 instructions to 6,310, against 4,050). Every comparison of two
    instances also paid 28 instructions to rule out a struct sequence;
    only instances of builtin classes check now.
  - A memory leak: every `threading.Thread` (each makes a
    `_thread._ThreadHandle`) left its handle's state, a lock among it, in
    a process-wide registry that nothing ever removed from, so a program
    that keeps starting threads grew without bound and paid an ever larger
    map's inserts. The registry now holds the states weakly (the handle's
    methods keep them alive) and sweeps dead entries when it doubles.
  - Iterator classes written in Python. `next(it)` of one went from the
    compiled call site through the builtin's full call path to a bound
    `__next__` call, about 900 instructions more than a `for` loop's step
    of the same iterator; it now steps a frameless `__next__` as `FOR_ITER`
    does (`self.i += 1; return self.i`: 2,046 instructions to 1,574,
    against 1,124). And a bare `raise StopIteration` that ends a
    frameless `__next__` built and unwound the exception through a full
    call: when a `for` loop, `list()` or `next(it, default)` is the
    catcher and nothing could see it (no store buffered, no tracer), the
    step now reports the end itself. Ending a loop over a used-up
    iterator went from 7,600 instructions to 1,700 (CPython 3,240), a
    20-item loop over a fresh one from 1,424 an item to 1,082 (1,080),
    and `list()` of it from 1,635 to 1,332 (1,107).
  - The frozen `itertools` classes' `__next__` (`return
    next(self._core)`) is now native, so `c.__next__()` of a `count`, as
    `threading` names its threads, costs 850 instructions instead of
    2,783 (CPython 554). Their `__iter__` returned the native core rather
    than the object, so a subclass's own `__next__` was skipped by `for`
    loops and `islice`; it returns the object now, as CPython's do.
  - `reversed(s)` of a string took the general type call, which built
    a new native constructor object for the call and released it again
    (taking the descriptor registry's write lock on the way out, though
    its comment promised a read probe), and copied the characters one
    `chars()` step at a time. Its pure constructor now admits `str` and
    `bytes`, the type-call path reuses one constructor per type, the
    registry's release probes under the read lock first, and an ASCII
    string's characters are copied by index: `reversed(s)` from 4,158
    instructions to 1,557 (CPython 907), `''.join(reversed(s))` from
    7,547 to 4,984 (4,340).
  - An `accumulate` without a function ended each loop through the
    general step (its pure step declined at the end): it now ends in
    place, as `zip`'s does (`for` over five items 5,297 to 4,155 against
    2,600), and so does a `pairwise`. A compiled `list(x)`, `tuple(x)`,
    `set(x)`, `dict(x)` or `str(x)` whose pure constructor declined (`x`
    a `map`, a generator) tried the same attempt again and three more
    before reaching the container lane; it goes there directly now, about
    380 instructions a call (`list(accumulate(xs))` 6,837 to 5,643
    against 3,147, `list(pairwise(xs))` 8,105 to 6,837 against 3,760).
  - `yield from xs` of a list in compiled code left at
    `GET_YIELD_FROM_ITER` and at the delegation's end in every generator:
    a three-item one cost 12,515 instructions against 2,303. Compiled code
    now takes a builtin sequence's iterator in place and steps a list's or
    tuple's cursor without leaving (5,734, the same as the equivalent
    `for` loop of yields), and a class whose `__iter__` is such a
    generator iterates in 6,299 instructions instead of 13,055 (2,538).
  - Keyword calls of the `itertools` classes (`product(xs, repeat=2)`,
    `accumulate(xs, initial=0)`) left compiled code at `CALL_KW` and bound
    their keywords through the general call, about 2,700 instructions:
    the adapter is now built in place (5,945 to 3,074, CPython 3,354).
    The combinatoric adapters also build each tuple straight from its
    items, without an intermediate vector (`list(product(xs, xs))` 12,046
    to 9,524).
  - `iter(obj)` of a class with a Python `__iter__` looked the method up
    twice uncached and called it as a bound method; it now calls the
    cached function directly, as `for` loops do (3,159 instructions to
    2,273, against 1,284). `struct.unpack` was a Python wrapper over the
    native one; like `pack`, it now reads a `bytes` or `bytearray` buffer
    natively and keeps the wrapper for other buffers and errors (2,088
    to 1,229, against 1,061).
  - A dict iterator under `zip` or `enumerate` (`heapq.nlargest(n,
    d.items())`, as `Counter.most_common` calls it) took the general
    step for every item, since only sequence cursors counted as ready to
    step in place. A dict iterator past its first, checked, step now
    counts too while its dict is unchanged (`zip(range(3), it)` over a
    dict's items 15,122 instructions to 12,227, `most_common(3)` 38,153
    to 33,766, against 18,348).
  - `isinstance(x, C)` for an ABC `C` asked, on every call, whether the
    metaclass keeps `type`'s `__instancecheck__`, by a string lookup
    through its MRO; the answer is now remembered per metaclass version
    (`isinstance(o, Base)` 1,238 instructions to 1,009, against 2,179;
    `issubclass(Impl, Base)` 2,442 to 1,922, against 2,052). A
    class-like instance's plain Python `__instancecheck__` or
    `__subclasscheck__` (the `typing` aliases') is called directly rather
    than as a fresh bound method (`isinstance(i, typing.Hashable)` 8,130
    to 7,753, against 4,649; the rest is its two Python calls).
  - A compiled `obj.attr = value` stored in line only over a scalar; one
    that replaced an object (`node.next = other`, `self.current = node`)
    took a helper, about 124 instructions more, even when another owner
    kept the old value. The in-line store now gives the old value up by a
    plain decrement when it isn't the last reference. A site that first
    added its attribute (a loop's first pass) settled on appending and
    took the helper for every later pass's replacement; it now replaces
    in line too. Replacing an object in 100 instances went from 30,957
    instructions to 17,297 (CPython 17,669), and a second pass's stores
    from 54,605 to 29,666 (29,001).
  - Fixed: the core loop's instance attribute stores left a finalizer the
    replaced value queued for the next safe point, so `holder.d =
    Dying()` ran the old object's `__del__` one statement late (at the
    next call) in every tier.
  - `dict(x)` from compiled code reached the general type call after the
    container lane declined it; the lane builds it now (a mapping, a
    lazy iterable of pairs, or an eager container).
  - A function's first call decides whether it is a frameless leaf; the
    decision allocated four vectors to walk the body, about 1,000
    instructions of a first call's 6,000 (CPython's first call costs about
    150). It walks the body (at most 64 instructions) in stack buffers
    now, and only generator-shaped code scans its body for a generator
    start: a first call of a fresh function went from 7,937 instructions
    to 6,611. The rest is building the code's tables and the first pass's
    site caches, which CPython does when it quickens the code.
  - Fixed: the frozen standard library's code cache named its artifacts by
    module alone, so two builds whose embedded sources differ (a merge
    base and a PR in the bench gate, a developer's branches) recompiled
    and replaced each other's artifacts at every start, about 14 million
    instructions a run (it also made whole-process A/B counts of two
    builds misleading). Artifacts are now named by module and source
    hash, and a write removes the module's day-old artifacts for other
    sources.
  - Stepping an instance whose class has a native `__next__` (an
    `io.StringIO` under `csv.reader`, a `for` loop over one) looked the
    method up by name on every step; it is found once per class version
    now. The CSV reader also updates its per-row state (`line_num` and
    its re-entry flag) in place rather than re-inserting it: reading 200
    rows went from 1,568,659 instructions to 1,482,021 (CPython 912,416).
  - Fixed: a `StopIteration` thrown into a generator that never started
    was converted to `RuntimeError`; CPython's PEP 479 conversion covers
    only the body past its start, so it escapes as it is there.
  - `setattr(obj, name, value)` of an attribute already there interned
    and hashed the name and stored it through a dictionary insert; it now
    replaces the value at the position it found (1,193 instructions to
    891, against 726). Fixed alongside: when the replaced value was its
    last reference, its `__del__` ran one statement late; that case now
    takes the full path, which runs it at once.
  - `format(x, 'g')` (and `%g`, the type-omitted form with a precision)
    copied the digits through four strings; it lays them out from the one
    scientific formatting and strips zeros in place (3,850 instructions to
    3,283, against 2,416). A test pins the output for 6,000 values and 15
    specs to CPython's.
  - A compiled `len(obj)` site whose leaf half declined an instance went
    through the builtin's lane to reach a frameless `__len__`; it
    evaluates it in place now (1,670 instructions to 1,245, against
    1,004). Operator and subscript dunder calls enter a warm leaf's
    compiled plan rather than its interpreted one.
  - The bench gate's A/B legs ran in a fixed order, PR, base, CPython,
    so every PR sample followed another program's run and every base
    sample a near-identical one's; a PR that changed no code could fail
    it, and this PR's Linux gate flagged `fib` and `richards` three runs
    in a row while both builds executed the same instruction counts with
    the same simulated cache misses and branch mispredictions (the PR's
    slightly fewer). The legs now run in a balanced order (PR, base,
    base, PR, then the mirror), two samples each a round.
  - Where the everyday battery's worst cases stand, measured on
    `argparse_ops` (2.1 times CPython's instructions): its 60 iterations
    are 85% warm-up. In steady state an iteration costs 2.1M
    instructions against CPython's 1.5M (1.37 times); iterations 2 to 60
    average 4.8M against 1.7M. Interpreted, an iteration costs 2.9M (the
    core loop averages 39 instructions a bytecode: its pc and
    instruction pointer live on the stack, so dispatch alone is about
    ten), and through iteration 60 the JITs add about 1M an iteration
    more than they save: tier 2's analysis of code it then rejects is
    about 8% of the case, the frame JIT's compiles 2%. `import argparse`
    costs 30M to CPython's 11M, spread over decoding cached code,
    interning its names and running module bodies, with nothing over
    3%.
  - A sweep of 198 more single statements (string, `re`, dict, list,
    call, `os.path`, `pathlib`, `datetime` and small standard-library
    operations) reads a geomean of 0.95 times CPython's instructions.
    From its tail: tier 2's generic `BINARY_OP` helper always took the
    interpreter's full operator dispatch, where compiled frames have
    direct helpers; it now builds two lists' or tuples' concatenation, two
    dicts' union, sets' algebra and `bytes` concatenation off its
    borrowed operands (`xs + [y]` in a loop 2,992 instructions to 2,251,
    against 1,461; `d | e` 3,261 to 2,340, against 1,727). `len()` of a
    range joined the builtin's fast half (2,026 to 1,053, against 980),
    and `dict(mapping, **kw)` copies the mapping once and interns its
    keyword names (4,329 to 3,712, against 1,560; the keyword call's own
    route is the rest).
  - Fixed: compiled code's check that an attribute certainly misses (ahead
    of calling `__getattr__`) probed the instance dictionary with a
    comparison that runs a colliding key's Python `__eq__`, from a
    frameless activation: the `__eq__` saw its caller's caller in
    `sys._getframe`, and ran four times a lookup instead of once. The
    probe now runs no Python and leaves such a dictionary to the full
    lookup. This was the bug that a stricter generic-share limit for tier
    2 had exposed; that limit still isn't adopted, since it now costs
    the `nbody` fixture 38% (tier 2 runs its boxed float arithmetic
    faster than the frame JIT does).
  - Tier 2's analysis runs on the thread that runs the program, and a
    trace of `argparse` building and running a parser 180 times
    (`WEAVEPY_JIT_TRACE=1`, about 200 ms in all) showed 44 ms of it
    there: 104 functions analyzed to compile 12 trivial ones. Three
    things cut that to about 20 ms (5% of the battery case's
    instructions, with the bench fixtures unchanged):
    - A method site that doesn't resolve types the method's body, a
      whole analysis of its own, and the answer wasn't kept: the analyzer
      asked again on every pass over every such site (12 analyses of one
      callee in a 22-instruction function). An attempt now remembers
      the sites that didn't resolve, as it did those that did (44 ms to
      32).
    - An analysis starts over for each loop it carves out, each retry
      with other assumptions and each callee it types, and nothing
      bounded the product: `_parse_known_args2`, 169 instructions, took
      160 passes an attempt, twice. Each attempt now has a work budget,
      counted in instructions passed over: 1,024 units and eight passes
      over the code itself, plus what the code's own calls and loop
      iterations have paid for (one unit for every eight). The costliest
      kernel among the bench fixtures uses half its allowance. An attempt
      that runs out stands as a rejection, so the frame JIT takes the
      code at once; code whose calls run long loops (16 iterations a
      call) waits instead, interpreted, until its work pays for twice the
      budget. `WEAVEPY_T2_FREE`, `WEAVEPY_T2_PASSES` and `WEAVEPY_T2_WPP`
      set the three numbers.
    - The plan's set of jump targets is a bitmap instead of a hash set
      built on every pass (the hottest line of the analysis; 1.2% of the
      case).
    What's left is mostly the cost of running the analyzer cold: about
    150 microseconds an attempt, most of it instruction-cache misses in
    code that last ran thousands of calls ago, on 100 attempts that
    reject. Cheaper rates were tried and cost the short numeric fixtures
    too much (work alone paying for analysis: `spectral_norm` 2.1 times
    slower, `nbody` 1.7), as did a budget summed over a function's
    attempts (`difflib`'s `find_longest_match` compiles on its second
    loop entry, after a first that fails).
  - A field of a natively served value (`dt.hour`) has no site memo, so
    every read takes the compiled site's slow path, where two lanes
    added on this branch (a bound native method's memo, a property's
    cached getter) had gone ahead of it: the `datetime_ops` fixture ran
    4.7% more instructions than the merge base on Linux. The native
    field is read first again (352.5M instructions to 340M).
  - Fixed: the `generators` fixture ran either 667M or 763M instructions,
    run to run, on any build (and always the higher with synchronous
    compiles), which the bench gate read as a regression one run in two.
    `sum(gen)` drains a generator's whole body in one step; the body gets
    hot and compiles during that step, and its native code needs more
    value-stack room than the step had sized the stack for. Every native
    entry was then turned away, and after 32 at one instruction the entry
    was given up for the rest of the run; how many entries were lost
    depended on where the step's periodic check happened to end it. The
    step now grows the stack when the native code arrives, and an entry a
    small stack turned away no longer counts against the entry (680M in
    every run of a quick build, 673M synchronous).
  - A compiled attribute read keeps two classes' field positions in line
    and up to four more in the site's table, but the table was consulted
    last: a third class's read went through the whole miss chain (the
    property, class-attribute and descriptor lanes, then the table, then
    an attempt to memoize the value as a class attribute, which a field
    never is) at about 1,000 instructions. `argparse` reads `action.dest`
    and its neighbors over three action classes: 120 such reads an
    iteration, 7% of its steady state. The table is now the first thing
    the slow path tries for an instance (an entry is for a class version
    at which the name resolved to the instance, so nothing ahead of it
    would answer otherwise): 1.908M instructions an iteration to 1.796M.
  - `getattr(cls, name[, default])`, which `inspect`, `typing`, `functools`
    and `dataclasses` call on every object they handle, cost three to
    four times CPython's instructions whenever the answer wasn't a plain
    hit: a missing name with a default (`getattr(cls, "__wrapped__",
    None)`) 1,761 against 579, `getattr(cls, "__name__")` 2,444 against
    558. Each call classified the name against two lists of dunders by
    comparing strings (some forty comparisons), asked `type` itself for
    the name, walked the class's MRO three more times, and for
    `__name__` gave up and took the full call. Now the two lists are one
    hashed table, `type`'s answer is remembered by name, `__name__` and
    `__qualname__` are read where they live, and the whole answer is
    kept for a class under plain `type` by its attribute version and the
    name object. The memo owns only scalars and builtin functions; any
    other value it borrows from the Python class whose dictionary holds
    it, so a value a class drops dies when it does. All six shapes
    measured now cost 610 to 630 instructions (CPython 560 to 600); in
    the `inspect_typing_ops` case this helper was 6% of the instructions.
  - Programs with a second thread. The battery's slowest case on a
    profile-guided build is `threading_queue_ops` (2.6 times CPython's
    time): a thread started and joined costs 180 microseconds against
    60, and an item handed to a worker through a `queue.Queue` 20,900
    instructions against 14,200. In the hand-off, `Condition.__exit__`'s
    `self._lock.__exit__(*args)` read a native method off a temporary
    and found the site's memo, then threw the answer away: the receiver
    could only leave by a plain decrement, which is never allowed once
    reference counts are shared between threads, so each read went on
    through the whole miss chain (1,750 instructions, twice an item).
    The read now releases the receiver as the core loop releases any
    operand when the plain decrement doesn't apply: 22,200 instructions
    an item to 19,300.
  - What a second thread costs everything else, measured by running
    single-threaded battery cases with one idle thread alive: 13% to 55%
    more cycles (`list_dict_basics` 13%, `collections_ops` 26%,
    `class_features` 34%, `enum_dataclass_ops` 55%), where CPython's
    don't move. Keeping reference counts plain in an experiment took
    back four fifths of it, the borrow counters' bias the rest: counts
    go atomic for every thread as soon as a second one registers (a
    locked increment or decrement costs about twenty cycles on x86), and
    compiled code's in-line releases and clones, which test that flag,
    call their helpers instead (5% to 20% more instructions). Under the
    GIL the counts could stay plain if no thread ever touched one
    without holding it; that isn't established today (118 blocks run
    with the GIL released, and a thread's start and its thread-local
    state's teardown run outside it), so it is the next piece of work
    of its size rather than a change to make in passing.
  - First steps toward plain counts with several threads. An audit build
    (a check, in the shared-count paths, that the updating thread holds
    the GIL) run over the thread tests found no update outside the GIL
    while a program runs, and two places at its edges. The main thread
    gave the GIL back when the main module returned and ran
    `threading._shutdown`, the exit handlers and the finalizers without
    it, beside daemon threads that still held it: it now holds the GIL
    from the main module through shutdown, as CPython's finalization
    does (a join inside gives it up while it waits). And a thread's
    thread-local caches were dropped by its destructors after it had
    given the GIL back: its entry in the traceback dumper's registry
    (its frame and exception stacks) and its interned names are now
    released by the worker while it still holds the GIL, and the
    docstring cache, the static-string table, the empty tuple and the
    `getattr` memo take the GIL to drop. The sixty-odd other
    thread-local caches that hold objects or strings (class handles,
    key tables, registries, memos) now take it too, and the command
    line's run holds the GIL from before the interpreter is built until
    it is released. With that, the audit over 24 groups of CPython's
    tests (threads, queues, futures, asyncio, sockets, subprocesses,
    multiprocessing, the C API) records no update outside the GIL by
    any thread while it lives, and none at a worker's exit; what is
    left is the main thread's last steps after the run (reading the
    exit status off the exception, its own destructors at process exit)
    and a fatal-error dump from a foreign thread. Still to do before
    counts can stay plain with several threads: those last steps, the
    same audit on Linux and Windows (their blocking calls differ), a
    flag of its own for "other threads exist" (the shared-counts flag
    stands in for it in two places), and a test job that runs the audit.
  - Reference counts stay plain with several threads. Under the GIL a
    count needs no atomic update as long as every thread that touches an
    object holds the GIL while it does, and that now holds by
    construction: a worker takes the GIL before its first touch of an
    object and keeps it on its guard stack through its thread-local
    destructors (the stack is the first thread-local the thread uses,
    so the last one destroyed), and no block that runs with the GIL
    released builds or drops an object (all 118 were read; one, a
    blocking `channel_send`, built its exceptions and dropped a
    withdrawn item inside the block, and now hands the outcome back
    out). Counts turn atomic, under the GIL, only when something will
    touch one outside it: free-threading, a thread the VM didn't start,
    the traceback watchdog, or a thread whose outermost GIL scope ends
    while others still run (an embedder reading a result, the command
    line's last steps beside daemon threads). Windows keeps atomic
    counts until its blocking paths get the same audit, and
    `WEAVEPY_ATOMIC_COUNTS=1` restores them anywhere. "Other threads
    exist" is a flag of its own now, for the three places that asked
    the shared-counts flag that question (frames made whole before a
    blocking call, retired code objects, pickle's pins). An audit
    build that checks the GIL at every count update ran over 36 groups
    of CPython's tests and the bundled thread tests with no plain
    update outside the GIL, on macOS and on Linux. On a release build
    one idle thread now costs the four battery cases measured before 3%
    to 8% more cycles (`list_dict_basics` 3%, `enum_dataclass_ops` 4%,
    `class_features` 5%, `collections_ops` 8%) where atomic counts
    cost 12% to 30%, and an item through a `queue.Queue` with three
    consumers 19,300 instructions to 16,800 (CPython 14,200). What is
    left is the cell borrows' lock word, which a second thread still
    turns on.
  - A thread back from a blocking call waited two switch intervals for
    a busy thread, and `sys.setswitchinterval` changed neither. The
    hand-off wants both clocks run out, the holder's turn and the
    waiter's wait, but the waiter's only started at the first
    checkpoint after the holder's had expired: 10 ms where CPython
    waits about 6. The two now run side by side, and the interval a
    program sets is the one the checkpoints use: 5.2 ms at the default,
    0.2 ms at 10 microseconds (CPython 6.2 and 0.18). A test that
    sleeps beside two busy threads took 21.5 s and takes 0.23 s
    (CPython 0.29 s).
  - A thread's interpreter shares its parent's table of leaf builtins
    instead of copying it (two hash maps and a vector of handles built
    at each start and dropped at each exit, a twentieth of a start and
    join). Starting and joining a thread: 522,000 instructions to
    463,000 with the change above (CPython 192,000, kernel included;
    in user space the cost is spread over the thread module's Python,
    a fresh allocator heap and interpreter for each thread, and their
    teardown).
  - Cell borrows stay lock-free with several threads too. A borrow took
    its cell's lock word (a compare-exchange, a thread-local read and a
    release store) from the moment a second thread registered: 93,000
    locked instructions a call of `collections_ops` with an idle thread
    alive, all of them these. Under the GIL the lock word orders nothing
    the GIL doesn't, and the borrow counter alone keeps a shared and an
    exclusive borrow apart, across threads as within one, so borrows
    now take the lock only once some thread may touch a cell without
    the GIL (the cases that turn counts atomic). The count of live
    lock-free guards, which decides whether a thread may hand the GIL
    over at a checkpoint, is the GIL holder's: a thread's own leave it
    when it really gives the GIL up and return with it. The lock word
    was also a deadlock: a thread blocked inside a set's membership
    test (its `__eq__` sleeping, writing or taking a lock) held the
    set's word, and another thread adding to the set spun on it with
    the GIL held, forever. Now the add waits for the first thread with
    the GIL released and then happens (CPython lets it through at once;
    the deferred-operation path that covers a nested mutation would
    have dropped it). The audit build, which now checks the GIL at
    every lock-free borrow as well, found none outside it over 45
    groups of CPython's tests on macOS and the thread modules on Linux.
    One idle thread no longer shows in the four cases: 0% to 0.6% more
    instructions, cycles within the 2% the runs spread over (3% to 8%
    more cycles before this, 13% to 55% two days ago).
  - A lock's waiter is handed the lock. Past five milliseconds a
    contended `Lock` or `RLock` acquire waited on the lock itself, GIL
    released, and got it only by waking in the gap between the
    holder's release and its next acquire. That gap is a few bytecodes,
    and it shrank as threaded code got faster: the first acquire
    against a holder that retakes the lock at once went from 10 to 40
    ms to 80 to 450 ms, and the hand-off test started to fail one run
    in three. A release now keeps the lock for a waiter that is past
    its turn (nobody else can take it meanwhile), as CPython's lock
    hands itself to a waiter of over a millisecond, and the waiter goes
    from its grace period to that wait without coming back for the GIL:
    5 ms for that first acquire (CPython 6 to 8).
  - A method that adds to a `__slots__` member runs in line. Tier 2 ran
    `self.a += 1; return self.a` in line only when `a` was an instance
    dictionary field; for a slot member each call went through the
    method helper (538 instructions against 128). The in-line form now
    covers a member slot of a class whose instances have no dictionary:
    126 instructions, a slotted `tick()` loop 4.2 times as fast.
  - Tier 2 keeps loops whose attribute traffic it handles in line. Its
    admission rule left any loop with more attribute operations than
    typed ones to the frame JIT, on the grounds that each attribute
    access costs tier 2 a helper call. Scalar fields of split-layout
    instances and laid-out slot members have been read and written in
    line for a while, so those accesses no longer count: the
    `attr_access` fixture's loop runs 1,183 instructions an iteration
    in tier 2 against 1,333 in the frame JIT (362 cycles against about
    400; CPython 3,329 and 1,115), the fixture 0.885 of its
    instructions. Both figures are still a hundred instructions an
    attribute operation: each access redoes its receiver's guard chain
    (about 60 instructions), and the two string field reads go through
    a helper (172 each); the next entry takes those on.
  - Tier 2's attribute accesses check less each time. Three cuts in
    the in-line path, measured on the `attr_access` fixture's loop (two
    scalar reads, two float fields read and rewritten, two `tick()`
    updates, two string fields compared):
    a string, bytes or object field that still holds the value its site
    read last finds that value's pin again in line (the helper's own
    first answer, 172 instructions each time before): 1,182 to 972
    instructions an iteration;
    an instance validated by one access of a local's field (an instance
    pin with no published dictionary, its values split over its class's
    names) stays validated for the accesses of that local that follow
    in the block, through in-line stores and field updates too, until
    something that can run code or reshape it (a helper's store, any
    other call, the local's rebinding): 972 to 874, a field read then
    written 161 to 118;
    and a site's class version and index are constants in its code
    instead of loads from the guard table (a guard never changes once
    made): 874 to 786. Cycles went 348 to 228 an iteration; the frame
    JIT ran this loop at 1,333 instructions and about 400 cycles, and
    CPython runs it at 3,329 and 1,115.
  - Integers past 64 bits. The battery's `uuid_secrets_ops` (1.6 times
    CPython's time) spends its time making and reading 128-bit values,
    and each step cost two to four times CPython's:
    `int(text, 16)` of 32 digits took 7,300 instructions, because the
    constructor's quick arms try a machine-int parse, decline on its
    overflow, and the full constructor's layers each try it again
    before the big value is built; the arms now build it themselves
    (2,800, 602 ns to 218; CPython 160 ns), as they do for long decimal
    text (456 ns to 207; CPython 143). Hex text is then tried before the
    general parse and read through a digit table (218 ns to 124).
    Arithmetic of a big value with a machine int promoted both sides,
    copying the big one: sums, differences, products, right shifts and
    masks now read it in place (`big + 1` 977 instructions to 664).
    `to_bytes` built a byte-order string and a copy of the value before
    looking at its arguments; a non-negative value now goes straight
    into the result, at any length. And a method called on a big
    `int`, a float, a tuple or a `bytes` object went through the method
    memo at every call from compiled code, whose per-site cache held
    lists, dicts, sets and strs only: the site now keeps the method for
    the receiver's kind, as it did for streams
    (`big.bit_length()` 804 instructions to 589).
  - Removing a key from a dict cost time in proportion to the keys behind
    it. The table keeps positions dense (the i-th key is entry i, which
    the iterators and the position caches rely on), so a removal moved
    every later entry down and renumbered the slot table: a cache that
    evicts its oldest key, a table of pending requests, an LRU touch
    (`v = d.pop(k); d[k] = v`), `OrderedDict.popitem(last=False)` and
    `move_to_end` were all quadratic. At 20,000 live keys, in ns an
    operation (CPython's in brackets): `OrderedDict` LRU 77,900 (195),
    `move_to_end` 87,100 (87), pop and re-insert 41,000 (155), add and pop
    the oldest 40,000 (107), a `WeakValueDictionary` window 45,600 (829).
    The removals a program makes in bulk (`del d[k]`, `d.pop(k)`, an
    `OrderedDict`'s, a dead weak value's) now leave a tombstone in the
    entry list, and positions stay dense through a rank index over the
    tombstones: a bitmap, a Fenwick tree over it that is built only once
    a tombstone sits past the front run (a queue's tombstones are all at
    the front, where a position is its entry less the run), and the last
    translation, which a walk by position continues from. The table
    closes the gaps in one pass when its entry list fills or tombstones
    outnumber keys, so each removal pays a constant share. Removals
    elsewhere (a namespace's `del`, a class's attribute) still shift, so
    a table that never takes a bulk removal has no tombstone and pays one
    test per positional access; the bench fixtures read 1.000 of their
    instructions. The same operations now: 378, 158, 143, 129 and 4,560
    ns, flat from 1,000 keys to 20,000 (`dict` FIFO by `next(iter(d))`
    282 ns, where CPython's own scan past its tombstones takes 6,400).
    The index's pointer first took the table from 48 to 56 bytes, which
    cost 16 bytes a dict in the allocator's size classes (a million
    two-key dicts 262 MB to 277 MB). The slot table is now one word, a
    pointer whose length is the shift's (compiled code tests the shift
    for a table without slots, where it tested the length), so a table
    is 48 bytes again and a dict takes what it took (262 MB); the
    fixtures read 0.997 of their instructions, a probe's mask coming
    from the shift it already loads.
  - What is left on those loops is the call, not the dict. Tier 2 ran a
    method call on a builtin value as two generic helpers: a load that
    allocated a bound method and pinned it for the rest of the
    activation, and a call that looked the builtin's kind up again
    (`d[i] = i; d.pop(i - 1000)` 2,088 instructions an iteration against
    the frame JIT's 1,247 and CPython's 1,248, and 169 ns against 108).
    A builtin value's method table never changes and its lookup runs no
    code, so for a method the core loop's leaf lane runs in place the
    load now leaves the receiver where the bound method would go and the
    call runs the builtin on it; an exit between the two rebuilds the
    bound method the interpreter expects. 1,384 instructions (119 to 129
    ns). The frame JIT still runs such a loop in 1,118: the two helper
    calls cost about 270 more than its method site, and a loop of
    container calls has no typed work for tier 2 to win that back with.
    So tier 2 now leaves a loop to the frame JIT when it makes such a
    call for fewer than four typed operations (`WEAVEPY_T2_METHODS`): the
    pop loop runs in 1,102 instructions, under CPython's 1,248, and pop
    and re-insert went 138 ns to 92 (CPython 130), a queue worker's loop
    4% faster, with the suite's loops that mix such calls with typed
    work (`chaos`, `go`, `raytrace`) within 1% either way.
    `OrderedDict` calls were the next share: the frame JIT tried its
    fused call (receiver, simple arguments, call in one helper) on every
    method call of a local, and a call with a keyword or a computed
    argument walked the instructions, declined, tried the native method
    a second time, and then ran through the method site anyway, about
    450 instructions each. Compiled code now makes the attempt only
    where the arguments can be what it serves, the second try is gone,
    and the fused arguments fold `%`, `//` and `>>` of two ints as they
    did `+`, `-`, `*` and the bit operations (`od.move_to_end(i % n)`
    1,594 instructions to 1,288, CPython 938; add and
    `popitem(last=False)` 3,515 to 3,039, CPython 2,201; with a plain
    key `move_to_end` is 1,050 against 941 and a store 824 against
    1,120). A keyword call of a native method (`popitem(last=False)`)
    also built a vector of cloned arguments for the method's leaf half,
    which now reads them in place (the add-and-pop loop 313 ns to 272;
    CPython 190). And `set.discard` and `set.remove` probed the set
    once to see whether the call could run without Python and then ran
    the general body, which probes again inside a comparison scope and
    replays the deferred-operation queue: a `str`, `int` or `float` key
    that one native probe settles is now removed by that probe
    (`s.discard(k); s.add(k)` 2,252 instructions to 1,348, 197 ns to
    111; CPython 1,530 and 122). Weak-value dictionaries (22,400
    instructions an insertion and expiry against CPython's 7,900, spread
    over the weak reference class's Python-level `__new__`, `__init__`
    and callback) are what is left of this group.
  - A scaling sweep (about 110 container and string operations timed at
    n and 8n keys under both interpreters, flagging a cost per operation
    that grows where CPython's doesn't) found more of the dict removal's
    kind, each an everyday idiom:
    Set operations copied their operands. A comparison (`a <= b`,
    `a == b`) took a snapshot of both sets first, so sets of different
    sizes took time in proportion to the larger to be told apart; the
    methods (`intersection`, `difference`, `issubset`, `issuperset`,
    the three `_update`s) built a new set from each operand, hashing
    every key again; and `a -= b`, `a &= b` and `a ^= b` computed
    `a - b` whole and copied it back into `a`. At 32,000 keys against
    three: `small <= big` 19.9 µs (CPython 57 ns), `big -= small` 1.56
    ms (243 ns), `big.intersection(small)` 1.46 ms (244 ns),
    `small.issubset(big)` 875 µs (103 ns), `big == other` of another
    size 37 µs (36 ns). The algebra now runs on the tables themselves
    (`setalg`): a stored key carries its hash, so nothing is hashed
    again and no `__hash__` runs; a pair of keys that needs a Python
    `__eq__` defers, which leaves the operation to the old path with
    nothing changed; and each operation walks the side it has to, the
    smaller one for an intersection, a subset test or a disjointness
    test, the right one for an in-place difference (planned with both
    sets only read, then applied by position). The same figures: 83 ns,
    331 ns, 162 ns, 111 ns and 61 ns, on a quick build. The method
    forms now keep the elements CPython keeps where equal keys differ
    (`{1, 2}.intersection({1.0, 2.0})` is `{1.0, 2.0}`, as the operator
    already gave).
    A dict's keys view did the same against a set: `small & d.keys()`
    built the 32,000 keys as a set first (1.18 ms; CPython 242 ns; now
    456 ns), as did `d.keys() >= small` and `isdisjoint`; they probe the
    dict's table with the set's stored hashes. `small - d.keys()`, which
    CPython answers by walking the dict (375 µs), takes 416 ns.
    A string built by `s += piece` in a loop copied itself at every
    append once the loop was compiled: the core loop grew a `str` local
    in place when nothing else held it, but the compiled binary
    operation didn't know its result was about to be stored back into
    its left operand's local. Its site now carries that local, and the
    helper lets the local go and appends where the string is (649 ns an
    append at 32,000 appends, growing with the length, to 50 ns flat;
    CPython 104 to 118). A concatenation whose left operand is a
    temporary nothing else holds (`a + b + c`'s second `+`) grows that
    one too.
    A function with n parameters took n² to parse and to compile: both
    duplicate-parameter checks scanned a vector, and every use of a
    local searched the names for its index. CPython's own
    `test_collections` makes a 150,000-field `namedtuple`, whose
    constructor is such a function: 117 s, now 1.5 s (CPython 1.9).
    And `int("x12")` in a `try`, the everyday test for a number, ran the
    big-integer parser at each of the three layers that reach the
    constructor's quick arms before the full constructor rejected it
    (the arms had started building big values a few commits back): the
    arms decline text that isn't digits at its first byte, 4% of the
    `exceptions` workload's instructions.
  - The sweep's constant factors, and two more cliffs found beside them.
    Copying a sequence's items moved each one through an iterator: an
    object returned by value travels as a tag byte and fifteen more,
    stored and reloaded unaligned, about twenty instructions an item.
    `tuple(xs)`, `a + b`, `t * n`, `(*xs,)`, slices, `list(xs)`,
    `xs.copy()`, `extend` and the snapshots `min`, `max` and `sorted`
    take now copy the items whole and take their counts in a second
    pass, and a vector that becomes a tuple hands its items over in one
    copy. At 1,000 ints: `tuple(xs)` 8.0 µs to 1.0 (CPython 1.9),
    `t + t` 10.1 to 1.9 (2.8), `t * 2` 9.9 to 2.4 (2.6), `(*xs,)` 6.4
    to 1.5 (3.6), `t[::-1]` 5.1 to 1.6 (1.6). A dict's or a set's
    entries copy the same way (`dict(d)` and `d.copy()` 5.6 µs to 3.7;
    CPython 3.2), and a list whose items all outlive it is released
    without rewriting its slots.
    `for x in reversed(xs)` in a loop tier 2 compiled stepped its
    iterator through the interpreter's general `next`, 41 ns an item
    (the same loop over the list itself 3.5): the reversed list's
    iterator steps in place, as a list's does (7 ns; CPython 22).
    A tuple's hash walked its items twice and reduced each int modulo
    the hash prime, and `hash()` first checked each item's hashability
    through a call: one pass, an int below the prime is its own hash,
    and scalars are checked in line (34 instructions an item to 13;
    `hash(t + (i,))` of 1,000 ints 9.0 µs to 2.8, CPython 3.4).
    A `memoryview` slice left compiled code for the interpreter and
    built four vectors on the way to a view that needs none (3,530
    instructions to 1,536; 283 ns to 152, CPython 72: the view's own
    copy, with its format string, is most of what is left).
    `str.count` of one character ran the substring search per
    occurrence (29 µs to 1.8 on a 33,600-character text, CPython 11.9).
    The first cliff: `b[i:j] = data` on a `bytearray` rebuilt the whole
    buffer as a list of int objects, spliced that, and wrote every byte
    back, whatever the slice's size, and `del b[i:j]` removed the
    slice's bytes one at a time, moving the tail for each. On a 1 MB
    buffer a four-byte store took 9.1 ms (CPython 171 ns) and
    `del b[:16]` 388 µs (72 ns). Both work on the bytes now: a store of
    the same length writes in place, any other moves the tail once, and
    an extended slice is stored or closed up in one pass (237 ns, and
    23 µs for the delete, which still moves the megabyte: CPython keeps
    a start offset, and that is what is left here).
    The second: merging dicts. `d.update(other)` gave up its one-pass
    merge when `d` held more than 32 keys (checking them for Python
    `__eq__` was thought too dear) and then stored key by key through a
    snapshot of `other`; `d.update(d)` did all of that to change
    nothing; `dict(pairs)` and `d.update(pairs)` made an iterator and a
    vector for every pair; and an items view was read as pairs like any
    iterable. The merge now probes with each key's stored kind and
    stops only at a key that needs Python (the keys before it are in,
    and the general path merges them again harmlessly), a dict merged
    into itself returns at once, a list or tuple of exact pairs is
    walked in place under one borrow, `zip` of two plain sequences
    builds its dict first, and an items view merges as its dict. At
    1,000 keys: `d.update(other)` with half the keys shared 68 µs to 27
    (CPython 34), `d |= other` the same, `d.update(d)` 46 µs to 66 ns
    (63), `dict(pairs)` 110 µs to 33 (31), `d.update(pairs)` 74 to 26
    (31), `d.update(other.items())` 103 to 4.0 (36), `dict(d.items())`
    131 to 4.4 (36), `d.update(zip(ks, vs))` 92 to 24 (40).
    Left: a generator of pairs (`d.update((k, v) for ...)` 136 µs
    against 63, the generator's resumption from native code),
    `dict(d, **kw)` (the keyword-spread call's own machinery, about
    6,000 instructions), small-dict merges at 1.3 to 2 times CPython
    (the new container's tracking and release), `list.pop(0)` and
    `xs * 2` (16-byte items against 8), and the `bytearray` start
    offset.
  - Bytes-like values were copied whole before anything read them. A
    second sweep, of 90 operations on 200,000-item buffers of each kind
    (`bytes`, `bytearray`, `memoryview`, `array`, and the containers),
    put `array[i]` at 870 times CPython's time, `struct.unpack_from` at
    61 times and `bytearray.decode` at 33. One accessor was behind most
    of it: the value's bytes as an owned vector, so a call that reads
    four bytes of a buffer first copied the buffer; and `array` is a
    Python class over a `bytearray`, each item read through
    `struct.unpack_from`, so indexing a large array copied all of it per
    item. The readers now borrow: `struct` reads and writes the buffer
    where it is, with native halves for `unpack_from` and `pack_into`
    (over a 200,000-byte `bytearray`: 5.1 µs to 109 ns, CPython 101;
    706 ns to 76, CPython 105), hashing, `zlib`, the codecs' functions,
    `int.from_bytes` and `str(b, encoding)` take a `bytes` object's own
    bytes, a new `bytes` is built from a slice in one copy where it took
    two (`a + b` and `bytes(bytearray)` at 200,000 bytes 11.2 µs to 4.6,
    CPython 4.6), and the codec engine returns well-formed UTF-8, ASCII
    and Latin-1 text as it is, where it decoded every byte to a code
    point and encoded the lot again (`bytearray.decode()` of 200,000
    bytes 636 µs to 15, CPython 26).
    The `array` class's item methods are native for plain indexes and
    values, as CPython's C type's are, each falling back to the Python
    method it replaces for anything else (other index and value types,
    every error): `a[i]` 26.7 µs to 61 ns on 200,000 ints (CPython 44),
    `a[i] = x` 1.5 µs to 56 ns (49), `a.append(x)` 503 ns to 66 (76),
    `a[i:j]` 3.4 µs to 526 ns (148), iteration 1.5 µs an item to 174 ns
    (63), and `tolist`, `count`, `index`, `in` and `fromlist` unpack or
    pack every item in one call.
    A `memoryview`'s plain byte reads and writes skip the shape and
    format machinery (`view[i]` 235 ns to 48, CPython 36; a run store
    375 ns to 225). `frozenset(a_set)`, `set(a_frozenset)` and
    `set(a_dict)` take the source's table with its stored hashes (11.9
    ms to 1.3 for 200,000 keys, CPython 2.4); `dict(zip(xs, ys))` keeps
    its direct build past 4,096 pairs (28 ms to 3.5 at 200,000, CPython
    9.0); list and tuple comparison settles two machine ints in line
    (425 µs to 211 for 200,000 items, CPython 192); `range(n)[k]` stays
    at machine width when it can.
    Two wrong answers came out of the new tests: `struct.unpack_from`
    read a non-int offset (an object with `__index__`, or a `str`) as
    zero, and unpacked from a released view; and a strided view is now
    refused with `BufferError`, as CPython refuses it, not gathered.
    Left: an array's slices and iteration (3.6 and 2.8 times CPython: a
    slice of an instance leaves compiled code, and the iterator's step
    goes through its slots), `view[i] = x` and `range(n)[k]` in compiled
    code (4 and 2.9 times, the same exit), `bytearray` methods (no
    native lane: `append` 130 ns against 41), SHA-256 itself (2 times:
    the hash's throughput, not its argument), and about forty other
    callers of the copying accessor (`io` has thirteen).
  - A third sweep, of 130 I/O, codec, text and library operations on
    large inputs, found the same kinds of cost in more places.
    `zip(*rows)` was quadratic in its rows: each step checked that no
    source was another's alias by comparing every pair, and a transpose
    has a source per row (20,000 rows of three: 404 ms, CPython 2.1).
    The answer can't change, so the zip keeps it from its first native
    step (sorted addresses when there are many sources): 2.3 ms. The
    grouping idiom that passes one iterator several times
    (`zip(*[it] * n)`) is the aliased case, and steps as before.
    A string slice with a negative bound or a step spread the whole
    string into a vector of code points first, so `line[-20:]` and
    `text[:-1]` cost the string's length: on 226,000 ASCII characters,
    `s[-20:]` 295 µs to 60 ns (CPython 63), `s[:-1]` 641 µs to 12 µs
    (5.8), `s[::-1]` 651 µs to 15 µs (101). ASCII text is sliced by its
    bytes.
    UTF-16 and UTF-32 went through the general codec engine's code
    point vectors even for well-formed text: a `str` is encoded straight
    from its text, ASCII as a byte and its zeros, and well-formed input
    is decoded in one pass (226,000 characters: encode 809 µs to 93,
    CPython 75; decode 878 µs to 166, CPython 67). Results match
    CPython's on 447 cases of well-formed and malformed input under
    every error handler.
    `x in a_bytearray` copied the buffer before searching it (5.2 µs
    to 0.17 for a hit near the front of 200,000 bytes; CPython 1.5).
    `list(b)`, `memoryview.tolist()`, `bytes(a_list)` and
    `bytearray(a_list)` converted item by item through the general
    protocols (5.5 ms, 10.7 ms and 1.5 ms for 200,000 bytes; now about
    0.2 ms each, CPython 0.8 to 0.9). `struct.iter_unpack`'s iterator
    steps natively (17.2 ms to 5.7 for 50,000 records, CPython 1.75).
    `bytearray` has a native method lane for `append`, `extend`, `pop`
    and `decode` (`append` 77 ns to 63, CPython 36), and compiled code
    reads `b[i]` and `len(b)` and stores `view[i] = x` in line (`b[i]`
    189 ns to 25, CPython 31; the store 204 to 48, CPython 42).
    `range(n)[k]` in compiled code 210 ns to 40 (77), `slice.indices`
    at machine width 252 ns to 104 (130), a forward stride slice of
    bytes checks its bounds once (`b[::2]` 137 µs to 52, CPython 25),
    and `bytes.translate` maps in one pass (173 µs to 121, CPython 70).
    Left from this sweep: `BytesIO.getvalue()` copies the buffer each
    call (CPython hands out its own bytes object until the next write),
    `re` on a `bytearray` or `memoryview` widens the whole subject per
    call, `BytesIO` reads and writes at 2 to 3 times CPython,
    `iter_unpack` at 3 times, UTF-16 decoding at 2.5 times.
    One thing the native `array` methods broke, which the ecosystem lane
    caught: the C API's `PySequence_Check` took an instance for a
    sequence only when its class's `__getitem__` was a Python function,
    so Pillow's `putdata(array(...))` refused the array. A natively
    served `__getitem__` on a class that declares itself a sequence
    counts too, as CPython's own `array` type does.
  - Iterating byte strings and arrays. `for b in data` over a `bytes` or
    `bytearray` left compiled code at every step for the interpreter's
    general `next` (39 ns a byte, CPython 21); both tiers now step them
    in place (8 ns). `sum`, `min` and `max` of one take its bytes
    directly (`sum` 22 ns a byte to 0.2; CPython 5.3). The array
    iterator's native step and the item methods read their instance's
    slots where the class lays them out, not by name (`for x in a` 72 ns
    an item to 42, CPython 35), and `list(a)`, `tuple(a)` and
    `sorted(a)` unpack the array at once when its `__iter__` is its own
    (91 ns an item to 21, CPython 15). An ASCII string's run with a
    negative bound (`s[:-1]`) is copied once from the text, not through
    a vector of bytes (14 µs to 6 for 226,000 characters, CPython 6.2).
  - `io.BytesIO` reads, `readinto` and writes after a seek went through
    the file layer's general path (its sibling stream, read-ahead and
    write-buffer checks, and a vector per read): `read(64)` 164 ns to 68
    (CPython 62), `readinto` 154 to 54 (44), a write over earlier bytes
    165 to 64 (46), and a `bytearray` written 146 to 62 (51). Each is
    now a fast half on the stream's buffer, declining a closed stream,
    one with bytes parked ahead, an exported buffer, and a stream read
    into its own buffer.
  - A fourth sweep, of 55 interpreter-level operations at n and 8n
    (compiling large and deeply nested code, calls with many arguments,
    deep inheritance, recursion, tracebacks, formatting, library
    algorithms), found two more growth cliffs. Compiling functions
    nested `d` deep cost about `d` cubed: each enclosing scope asked for
    each nested function's free names, recomputed from the whole subtree
    every time (80 nested closures, 47 ms to compile, CPython 2.1). The
    free names are kept for the compilation, by the function's place in
    the tree: 3.6 ms. And `deque.rotate` made room at the front one
    rotation's worth at a time, so every few rotations shifted the whole
    deque item by item (`rotate(n // 3)` on 4,000 items: 17.6 µs, CPython
    0.6); the room is now as large as the deque, made by moving its
    items once, and a rotation trades its items with the free slots as
    one block (4.0 µs). `extend` and `extendleft` of a list or tuple are
    native (`extendleft` of two items 309 ns to 194, CPython 93); a
    generator still goes in item by item, so an exception partway leaves
    the items before it, as CPython does, which needed the dispatch's
    by-name rule for `extend` (materialize the iterable first) to leave
    a plain class's native methods alone. Generator chains, which cost
    more per level the deeper they go (16 levels: 85 ns a level-step,
    CPython 16), are left for now.
  - `re` over a `bytearray` or a `memoryview` (how h11 and urllib3 parse
    a socket's buffer) converted the whole subject to code points on
    every call, so a search near the front of 200 KB cost 28 µs (CPython
    0.27) and a `findall` over it 24 ms (0.17). The bodies that run no
    Python code (`search`, `match`, `fullmatch`, `findall`, `split`,
    `finditer`, and `sub` with a bytes replacement) now read a
    `bytearray`, or a plain view's window of a `bytes` or `bytearray`,
    where its bytes are, and return `bytes` pieces as CPython does (0.47
    µs and 0.24 ms). Results equal the old ones on 524 cases over five
    buffer kinds.
    `bytes.fromhex` read its text as a vector of characters: ASCII text
    is now read by its bytes through a digit table (51,200 bytes: 6.3 ms
    to 1.4 for five, CPython 1.4 for five; errors still come from the
    character reader, so their positions are unchanged).
  - `{**d}` and `f(**kw)` into an empty dict inserted the source's keys
    one at a time, rehashing and growing the table (200,000 int keys
    13.3 ms, str keys 19.9 ms; CPython 1.9 and 2.8): both the core
    loop's arm and the full handler now copy the source's table whole
    when they can, and merge a display's `**d` into a non-empty dict as
    `dict.update` does (1.9 and 3.4 ms). A deque's `in`, `count` and
    `index` compare plain items (numbers, strings, bytes, `None`)
    natively before the Python loop that any other item needs (`x in d`
    of 200,000 ints 2.5 ms to 1.9; CPython 2.5), and `index`'s error
    reads as CPython's.
  - A sweep of 75 class-protocol operations against CPython (named
    tuples, dataclasses, enums, getters, dunders, iterators) put
    `operator.itemgetter` on a named tuple at 13.7x (479 ns, CPython
    35): its fast half took only exact tuples, lists and dicts, so a
    subclass declined through seven call lanes to the full body. It now
    reads a subclass's payload when the class keeps the base's
    `__getitem__` (96 ns). `methodcaller` read its three fields by name
    and built a bound method and keyword list for every call; it now
    reads them at their slots and calls a plain instance's Python method
    with the instance first (502 ns to 358; CPython 99). `str(x)` of an
    instance with only a Python `__repr__` looked `__str__` up along the
    MRO and built a bound method to probe for `__repr__` (217 ns to 148;
    CPython 64), and `f'{x!r}'` went through a bound method and a Rust
    string (241 ns to 125; CPython 58): both call the function directly
    now, and `str(x)`'s error for a non-string result is CPython's.
  - A frameless `__next__` could end at a bare `raise StopIteration`
    only with no attribute store buffered, so the usual shape (`self.i
    += 1` ahead of the exhaustion test) ran the whole last step as a
    frame, raised, and caught (`list(It())` of three items 1.87 µs,
    CPython 0.62): the buffered stores now land as a return lands them,
    and the step ends as exhausted (0.93 µs). `next(it)` without a
    default still declines on such a step, since its full call raises
    the exception with its traceback and would repeat the stores.
  - A named tuple built with a default filled in (`P(1)` of
    `namedtuple(..., defaults=...)` or a `typing.NamedTuple` with a
    default) or with keywords (`P(x=1, y=2)`) ran the generated
    `__new__` as a frame and went through `object.__new__`'s seeding
    (743 and 914 ns; CPython 228 and 340): the construction lanes now
    place keywords by field name and take the rest from `__new__`'s
    defaults as they stand, building the tuple directly (256 and 279
    ns). A rebound `__defaults__` or `__new__`, and every call that
    binds otherwise, still runs the function.
  - The frameless `f(*args)` path took only plain functions given
    their exact arity, so `obj.m(*args)` (a method read as an attribute
    first) ran as a frame, and a spread short of the arity went through
    the keyword binder: a bound method's receiver now binds first, and
    trailing parameters come straight from the positional defaults
    (`obj.m(*args)` 243 ns to 136, CPython 87; `f(*(1,))` with a
    default 84 to 74, CPython 45).
  - `a > b` of a class that defines only `__lt__` looked up `__gt__`,
    found `object`'s, bound and called it to get `NotImplemented`, then
    went through the general protocol to the reflected `b.__lt__(a)`
    (341 ns, CPython 130; `max()` over 50 such instances 11.7 µs,
    CPython 5.6). `object`'s orderings are now recognized per class and
    skipped, and two instances of one class call the reflected method
    directly, in compiled code as a frameless leaf (73 ns; `max()` 5.5
    µs). `weakref.ref` calls have a leaf half that calls the referent's
    deref closure in place (78 ns to 45, CPython 26), and `r(1)` raises
    CPython's `TypeError` instead of ignoring the argument.
  - `for x in itertools.chain(xs, ys)` stepped each item through six
    layers (the core loop's lazy step, the zip check, the itertools
    machine's dispatch, then a peek and a skip of the active cursor):
    349 instructions an item (two 100-item lists 6.3 µs, CPython 2.1).
    The core loop's lazy step now takes `chain` first, and the active
    list, tuple or range cursor is read and stepped in one call (173
    instructions; 4.2 µs).
  - A compiled frameless leaf (a getter, a `__hash__`, a comparison)
    cached where an instance keeps a field only for split layouts. An
    instance whose `__dict__` was materialized (a `cached_property`
    computed, `vars(obj).update(...)`, anything `copy` or `pickle`
    rebuilt) resolved the field by name and checked its class on every
    read, about 500 instructions (`hash(obj)` of `return hash(self.x)`
    151 ns against 105 for a split instance). Its position in the
    published dictionary is cached too and checked by name as read
    (116 ns).
  - `shlex.split` reads its input one character at a time
    (`instream.read(1)` of a `StringIO`), and each read took the text
    layer's whole path: the characters' bytes copied out, checked as
    UTF-8, newline-translated and un-bridged into a new string, about
    650 instructions. A read of ASCII characters with no `\r` now copies
    them straight out of the buffer as a leaf half (`shlex.split` of a
    five-word command 25.5 µs to 21, CPython 14). A read past the end
    keeps the position a seek left, and a closed `StringIO`'s error
    drops the period, as CPython's does.
  - Compiled code ran a container method's kernel in line only for a
    receiver in a local (`x.append(v)`): one an expression left on the
    stack (`self.items.append(v)`, `d[k].append(v)`) loaded the method
    through the method-site helper and called it through the call-site
    helper, about 145 instructions more (`o.l.append(1)` 34 ns, CPython
    24; `d[k].append(1)` 40, CPython 31). The stack's receiver now has its
    type checked in line too and the kernel called with the result in the
    slot above; the receiver is released as the full call releases its
    operands (a temporary's finalizers run before the next statement) and
    the result moved into its slot (28.5 and 32.4 ns).
  - `OrderedDict.fromkeys` stored its keys one subscript at a time in
    Python (270 keys 21.2 µs; CPython's C loop 12.7). An exact
    `OrderedDict` now takes a list's, tuple's or str's keys through
    `dict.fromkeys` and its native update in one pass (10.0 µs);
    subclasses keep the loop for their own `__setitem__`, and an
    unhashable key still raises from the loop, which words the error as
    CPython's `OrderedDict` does.
  - Tier 2's `len()` and `next()` of an instance with a native leaf
    dunder (`len(deque)`) looked the dunder up along the MRO on every
    call (190 of the 270 instructions a `len(dq)` cost): the class now
    caches the builtin it resolves per version.
  - UTF-16 decoding of ASCII text checked each unit, gathered the low
    bytes into a vector, then validated and copied them into the string
    (110 KB 47 µs, CPython 19): it now checks eight bytes at a time and
    packs each word's four low bytes straight into the string's
    allocation (22.5 µs).
  - The native pickler and unpickler knew `bytes` but not `bytearray`,
    so protocol 5 (the default) sent any data holding one to the Python
    pickler (64 KB `dumps` 35.8 µs and `loads` 39 µs; CPython 2.2 and
    1.5). Both now handle `BYTEARRAY8`, memoized as CPython's pickler
    memoizes it and framed as it frames one (8.2 and 3.2 µs; the bytes
    written are the Python pickler's exactly).
  - `int.from_bytes` of a short `bytearray` or `memoryview` took the full
    method (2,000 four-byte memoryview slices 1.3 ms, CPython 0.46): the
    leaf half now reads them in place (0.39 ms), and a released view
    raises `ValueError` as CPython's does. `struct.iter_unpack`'s step
    reads its iterator's state at the class's slot places instead of by
    name (50,000 items 6.1 ms to 4.8; CPython 2.0), and a `bytes`
    subclass reaches the core through a view instead of failing.
    `array("d", floats)` checked its items' types in a Python loop:
    a native check now (25,000 floats 967 µs to 299; CPython 429).
  - `zlib.crc32`/`adler32` and `hashlib`'s constructors and `update`
    copied a `bytearray`'s or `memoryview`'s whole buffer before reading
    it: they read it in place now (`crc32` of 200 KB 13.2 µs to 7.5,
    CPython 8.4). `adler32` took a modulo per byte; it reduces once per
    5,552-byte block, as zlib does (473 µs to 72; CPython 12), and
    reduces its starting value even for no data, as zlib does. A released
    view raises `ValueError` and a strided one `BufferError` in all of
    them, as CPython's do. (SHA-256 itself is the `sha2` crate's portable
    code, about half OpenSSL's AVX2 speed on this machine.)
  - Iterating a memoryview made an object of every element first, then
    walked that snapshot (`for b in memoryview(data)` over 200 KB 9.6 ms,
    CPython 4.9). A plain byte view of a `bytes` object now steps as the
    bytes do, sharing their storage when it covers them (1.4 ms), and one
    over a whole `bytearray` steps the bytearray live, so a store made
    mid-loop is seen, as CPython's iterator sees it (the snapshot missed
    it). A released view's error reads as CPython's in `iter`, `tobytes`
    and `tolist`.
  - `bytes.fromhex` now decodes runs of whole pairs, a bad digit found
    from the table's high bits, before looking at whitespace (400,000
    digits 520 µs to 347; CPython 263). `b"".join` of `bytearray` parts
    reads them in place instead of copying each into a part list first
    (2,000 parts 53 µs to 22.6; CPython 26).
  - `memoryview.tobytes()` copied a contiguous view's bytes twice (200 KB
    17.9 µs, CPython 5.8): once now (6.0 µs). A strided one-dimensional
    view is gathered in one read of its buffer instead of a buffer read
    per element (`mv[::2].tobytes()` 3.0 ms to 0.37; CPython 0.64).
    `bytearray.extend` of a list or tuple of ints took the full method
    (four ints onto 200 KB 563 ns, CPython about 220): the leaf half takes
    them, all checked first (171 ns).
  - `next(iter(d))` (a dict's first key) took `next`'s full call for a
    dict or dict view's iterator, and `iter()` of a view the general
    builtin path (`next(iter(d))` 188 ns, CPython 78; `iter(d.values())`
    106 ns, CPython 61). `next`'s leaf half now steps a dict iterator as
    `for` does, leaving a changed dict and the end to the full call, and
    `iter`'s takes views and `mappingproxy` objects (118 ns and 64;
    `next(iter(d.items()))` 291 ns to 180, CPython 141).
  - Compiled code called an instance's `__getitem__` directly only when
    it was a Python function, so every subscript or slice of an `array`
    (whose `__getitem__` is a native method with a leaf half) left for the
    core loop, and tier 2 took the general subscript path for it. Both
    tiers now call a plain class's native leaf half in place, released as
    the full call releases its operands (`a[i:i + 4]` 5,050 instructions
    to 2,070 and 502 ns to 217, CPython 168; `a[i]` 84 ns to 59, CPython
    63). The slice reads its source's seven slots by position once the
    class layout matches, instead of by name. `a + b` and `copy.copy(a)`
    ran Python methods: they're native now, and compiled `+` of two
    instances of one class calls a native `__add__`'s half in place
    (`a + b` 1,075 ns to 202, CPython 85; `copy.copy` 673 to 350, CPython
    209). `len()` of an instance with a native `__len__` caches the half
    itself rather than finding it again on every call.
  - `operator.methodcaller`'s native call had no leaf half, so compiled
    code left for the core loop on every call, and the native read its
    fields, the method and a bound method through the general paths
    (`methodcaller("lower")("ABC")` 535 ns, CPython 78). A leaf half now
    runs a native value's leaf method (a `str`, `bytes`, `list`, `dict`,
    `set` or `int` receiver, positional arguments only) in place (106 ns;
    `dict.get` through one 573 to 108, CPython 59; `sorted(words,
    key=methodcaller("lower"))` 377 to 129 ns an item, CPython 105). When
    the half declines (a Python method of an instance, or an `itemgetter`
    of a Python `__getitem__`), compiled code runs the native body in
    place with the instance first, as the core loop's rewrite of the call
    passes it, instead of leaving for the core loop (`methodcaller("f",
    1)(obj)` 515 ns to 184, CPython 75).
  - A store through a class's own `__setattr__` looked the hook up along
    the MRO on every store, twice when it was Python (`o.x = i` with a
    one-line Python hook 3,670 instructions, CPython 1,230). The class
    now caches its Python and native hooks per version (3,385). The rest
    is the hook's activation in the core loop: compiled code leaves for
    it on every store.
  - Building an `itemgetter`, `attrgetter` or `methodcaller` ran its Python
    `__init__`, whose `*items` takes a frame (`itemgetter(1)` 321 ns, CPython
    121; `attrgetter` 416, CPython 151; `methodcaller` 389, CPython 108).
    The exact classes now have pure constructors that lay their slots out
    at once (189, 178 and 206 ns); a subclass, keywords to `methodcaller`, a
    name that isn't a `str`, or a class changed since registration take the
    Python `__init__`.
  - A keyword call of a native method or function took the core loop's
    keyword lane: the names copied into strings, the operands into
    vectors, and the general call (`xs.sort(key=None)` 279 ns, CPython 90;
    `sorted(xs, reverse=True)` 335, CPython 207). `list.sort` and `sorted`
    now have keyword halves for no key and a plain flag, bound as the
    existing keyword halves bind (with keyword-only and positional-only
    parameters marked, so `xs.sort(None)` and `sorted(iterable=xs)` still
    raise), and the sort they share also takes tuples of ints and strings
    (`pairs.sort()`). `xs.sort(reverse=True)` 286 ns to 108, `sorted(xs,
    key=None)` 335 to 186. The per-call lookup of a builtin's keyword
    half took a lock each time: a per-thread cache answers it.
  - `list(product(...))` and its kin stepped each row through four layers
    of the lazy-iterator step (`list(product(range(5), repeat=3))` 592
    instructions a row, CPython about 200). `list()` of a combinatoric
    iterator (`product`, `permutations`, `combinations`,
    `combinations_with_replacement`, a bounded `repeat`) now steps the
    machine to its end directly (478). The rest is the tuple itself: a
    per-thread free list for small tuples, parked at their last release,
    made no difference (the allocator's own free and malloc cost what the
    list's push and pop do).
  - More keyword calls in place: compiled code builds `dict(a=1, ...)` from
    the keywords as the core loop's arm does (400 ns to 126 in the
    container, CPython 107), and `s.encode(encoding=...)` and
    `s.split(sep=..., maxsplit=...)` take keyword halves (263 to 117, and
    361 to 214). Keyword halves can mark a parameter `?name`, optional but
    positional too, so `s.split(maxsplit=1)` binds without its `sep`.
  - The keyword sorts also take a key whose keys compute without running
    code: `len` of strings and built-in containers, an `itemgetter(i)` of
    tuples or lists (its index read once for the whole sort), or an
    instance whose native `__call__` has a leaf half (`attrgetter`). The
    keys sort as CPython decorates them, stable in both directions
    (`sorted(items, key=itemgetter(1))` of ten pairs 6,530 instructions to
    4,300, 995 ns to 600; CPython 392). `sorted` takes a dict or a dict's
    view too (`sorted(d.items(), key=itemgetter(1), reverse=True)`).
  - A callback that calls an instance with a native `__call__` (`map(itemgetter(1),
    xs)`, a `key=attrgetter("n")`) looked `__call__` up along the class's
    MRO and found its leaf half again for every item, and cloned both
    operands (893 instructions an item for `map(itemgetter(1), pairs)`).
    The class now caches the half per version, and the call passes views
    of the operands (608).
  - `random.randint`, `randrange` and `choice` ran `random.py`'s Python
    methods over the native `getrandbits` (`randint(1, 100)` 340 ns, CPython
    171). For the `Random` class itself, unchanged since import, with an
    instance that doesn't override `_randbelow` or `getrandbits` and plain
    int arguments (a list, tuple or ASCII string for `choice`), they're
    native now, drawing as `_randbelow_with_getrandbits` draws, so a seeded
    stream is the same as CPython's (108, 94 and 109 ns; CPython 171, 157
    and 167). `shuffle` of a list is native the same way (100 items 13.5
    µs to 3.0; CPython 13.7). Anything else calls the Python method, as
    does every call while a trace or profile hook is set (a debugger steps
    into `randint`: `test_pdb` does). (A native `uniform` was slower than
    the compiled Python one, whose `self.random()` compiled code already
    calls natively: its guards cost more than the call.)
  - `copy.deepcopy` walked every container through `copy.py`'s Python
    dispatch (a small nested dict 6.3 µs, CPython 3.8; fifty rows of dicts,
    lists and tuples 228 µs, CPython 153). A tree of exact dicts, lists and
    tuples over `None`, bools, ints, floats, strings and bytes, with no memo
    given, is now copied natively as `copy`'s own table copies it: shared
    parts stay shared, cycles are kept, and a tuple whose items all copy to
    themselves is returned itself (1.4 µs and 22 µs). Anything else in the
    tree, a memo, a tree over 200 deep, or a trace hook takes the Python
    function.
  - `Counter.most_common(n)` ran `heapq.nlargest` in Python over the
    items, with an `itemgetter` key (ten counts, `most_common(3)` 4.4 µs,
    CPython 1.8). An exact `Counter` whose counts are all ints now sorts
    them natively, largest first and equal counts in insertion order, as
    `nlargest` orders them.
  - A disabled level's `logger.debug(...)` ran two Python calls, `debug`
    with its `*args` and `**kwargs`, then `isEnabledFor` (214 ns, CPython
    141). `Logger`'s five level methods are native now: on a logger whose
    class keeps `logging`'s own `isEnabledFor`, with the logger disabled or
    `False` cached for the level, no keywords and no trace hook, they
    return at once; everything else is the Python method (119 ns; `info`
    186 to 107, CPython 106). And compiled calls of a native method on an
    instance ran it in place only when the instance had no attributes at
    all: now when it has none of the method's name (a `Logger`, the
    `random` module's `Random`).
  - A call binding a `*args` tuple moved the surplus arguments into it one
    at a time through an iterator, each by way of the stack: they move in
    one copy now (`f(*t)` of three items 1,166 instructions to 1,120).
  - A builtin type called with keywords naming its next positional
    parameters in order (`int(text, base=16)`, `enumerate(xs, start=1)`,
    `str(b, encoding=...)`, `bytes(s, encoding=...)`) took the general
    keyword call (341 ns for that `enumerate`, CPython 145; `int` 300,
    CPython 201). Compiled code calls it as the positional call it is, the
    keyword values already in the positional places (131 and 75 ns in the
    container's build, where the positional calls take 122 and 58).
    `zip(xs, ys, strict=True)` and `map(f, xs, strict=True)` of a plain
    `bool` flag are built natively the same way (396 ns to 202 in the
    container; CPython 321).
  - `b.decode(errors=...)` and `b.decode(encoding=...)` of bytes and
    bytearrays take a keyword half too (270 ns to 165 in the container;
    CPython 103), and the full method now rejects an unknown keyword with
    CPython's `TypeError`, where it ignored it. `max(xs, default=0)`,
    `min(...)` likewise (no key: the positional half, or the default for an
    empty list or tuple; 298 ns to 133 in the container) and `round(x,
    ndigits=2)` (its positional half, 394 to 223).
  - `BytesIO.getvalue()` copied the whole buffer on every call (34 µs for
    a 1 MB stream, CPython 23 ns, which hands out its bytes object until
    the next write). The stream keeps its last result now and returns it
    again until a write, a truncate, a re-`__init__`, a `__setstate__` or
    a `getbuffer()` (whose view can write in place) changes the buffer,
    and a stream made from a bytes object starts with that object (70 to
    90 ns a call at any size).
  - `l.sort()` of a list of floats compared them through the general
    comparison (6,963 µs for 20,000 floats; `sorted()` of the same list
    1,645, CPython 2,118 for both): it compares two floats directly now
    (1,628 µs), as `sorted()` did.
  - `pickle.dumps(1)` took 1,768 ns (CPython 674) and `pickle.loads` of a
    small stream 1,751 (CPython 344). Each call ran two Python frames
    (the stand-in built-in object's `__call__` with its `*args` and
    `**kwargs`, then the Python `dumps`) before the native encoder, and
    the encoder's guard then checked the code and defaults of 52 Python
    functions (30% of the call's instructions). `dumps` and `loads` are
    built-in functions now, as CPython's are, running the native engine
    with no Python frame and anything it declines in the Python pickler
    directly. And the guards check each function once per change to any
    function's code or defaults (a count kept for this, never reset),
    and otherwise only which functions the classes and tables hold (789
    ns and 1,049). The tables themselves aren't walked either while their
    dicts' mutation stamps hold (the unpickler's has 70 entries, a third
    of the call's instructions), and `loads`'s default `encoding` and
    `errors` are made once: 760 ns and 756.
  - `list(filter(None, xs))` and `filter(bool, xs)` over a list or tuple
    stepped the filter once an item (153 instructions each; 5,564 µs for
    200,000 ints, CPython 2,552). When every item left has a truth that
    runs no code, the items kept are counted, then copied at once, and the
    source is stepped past its end as stepping it leaves it (4,164 µs to
    1,848, or 5.3 ns an item for 1,000 items, CPython 13.4).
  - `struct` unpacks of one or two numbers built a list and then the tuple
    from it, and counted the format's values on every call: the tuple is
    built directly now, the count kept with the compiled format
    (`iter_unpack` 1,249 instructions an item to 1,061).
  - A `Vec` of plain data became a `bytes` (or another shared slice) one
    element at a time: it's one copy now (`pickle.dumps` of 200 KB of
    bytes 21.4 µs to 18.5).
  - A stepped slice (`b[::2]` of 200 KB) took its items through a
    stepping iterator, a capacity check and a bounds check each: it writes
    them from an exact-length range now, indexed unchecked within the run
    the count proves (54.5 µs to 26.2, CPython 26.9; bytes 29.5, CPython
    33.8). `bytearray * n` copied the operand before repeating it (17.2
    µs to 11.3, CPython 13.0), and `bytearray.translate` copied the
    receiver and looked bytes up in a table checked at every byte (155 µs
    to 72, CPython 88): both read the bytearray in place now, translate
    after it has its table and deletion set, as CPython reads them.
  - `BytesIO.getbuffer()` and every other `bytearray` export registered
    itself in a map hashed with SipHash (three hashes a view, about a
    tenth of `getbuffer()[0]`), now the interpreter's fast hasher; and a
    memoryview's format is a shared string, so a slice of a view no longer
    allocates a copy of it.
  - `BytesIO.write(view[i:i + 64])` took the full method, which copied
    the view's bytes out first, and slicing the view took five checked
    cell borrows to copy its layout (2,828 instructions a write and
    slice). A one-dimensional view of unsigned bytes now writes from where
    its bytes are, and the view's layout is read guard-free (545 µs for
    2,000 writes to 367, CPython 265). The full method now raises
    CPython's `BufferError` for a strided view and `ValueError` for a
    released one, where it wrote the first and accepted the second.
  - Every native entry into the interpreter (an iterator step from
    `csv`, a callback from a C extension) pushed the interpreter's pointer
    and its four thread handles onto thread-local stacks and popped them
    after, about 230 instructions an entry and six entries a `csv` row.
    When the interpreter and its handles are already on top, as for a
    nested entry, nothing is pushed or popped (a 5,000-row `csv` round
    trip 7.27 ms to 6.98).
  - `csv.writer.writerow` stepped every row through the interpreter's
    iterator protocol, one entry a field, and made each number's text a
    Python string before joining it. A list or tuple of strings, numbers,
    bools and `None`s is read at once now (writing those runs no code, so
    a live iteration would see the same items), and numbers and bools are
    joined as text (5,000 rows 3.49 ms to 2.49, CPython 2.92).
  - A compiled `for v in d.values()` stepped the view through the general
    dict iterator (251 instructions a value, CPython 139), where keys had
    a step of their own: values take the same direct step now, the dict
    unchanged since the first step and its length checked (189).
  - `format(x, "g")`, `"e"` and `%g` rounded every float through Rust's
    exact formatting, which for most values falls back to big-number
    arithmetic (two thirds of `format(1.5, "g")`'s 3,938 instructions,
    CPython 2,291). For a zero or normal float at no more than 15
    significant digits whose shortest round-trip digits fit, those digits
    padded with zeros are the correctly rounded ones (the shortest form is
    within half an ulp, under half a unit of the 15th digit), so they're
    used as they are (3,237). A test checks every precision from 0 to 20
    across the exponent range against `decimal`'s rounding of the exact
    binary value.
  - `decimal.localcontext()` took 54 µs (CPython 0.7): nearly all of it
    `Context.copy()`, which ran `Context.__init__`'s nine validating
    attribute setters and signal-dict checks over a context's values,
    already valid (243,000 instructions). The copy sets them as they are
    now and builds its own flag and trap mappings (56,000; `copy()` 43 µs
    to under 10, `localcontext()` to 16).
  - `list(accumulate(xs))` with no function over a list or tuple stepped
    the adapter once an item through four layers (741 instructions an item
    of a ten-item list, CPython 424). Its running totals of machine ints or
    floats are computed at once now, the adapter committed as its last step
    leaves it only when every total is native (359). And `zip` of three to
    eight list or tuple cursors checks and steps them in one pass, not two
    (`for x, y, z in zip(a, a, a)` 1,064 instructions a step to 1,025).
  - A compiled call of a `functools.partial` read the partial's stored
    function, arguments and keywords up to three times (for a pure leaf,
    then a builtin, then a bound call), each through a thread-local and a
    slot-layout check: they're read once now and the path chosen from the
    function's kind (`partial(f, 1, c=3)()` 3,021 instructions to 2,766,
    CPython 2,191).
  - `f.read(4096)` of a buffered binary file took the full native method
    (its argument parsing, checks and dispatch layers, 1,700 instructions
    beside the copy) even when the bytes were in the read-ahead already.
    The method's leaf half now serves such a read from the read-ahead, an
    open, readable file with nothing written to flush (2,635 instructions
    a read on average to 1,932, half the reads refilling the buffer).
  - The macOS `torch` probe in CI twice panicked with "cell is already
    borrowed" in the builtin-method memo, a cache shared by the whole
    process. Its lookups now go without it when it is borrowed, and a
    store that finds it borrowed is skipped, so no lookup can panic there.
  - A `re` search whose pattern starts with a literal stepped the subject
    one unit at a time to the prefix's first character, with a bounds and
    an end check at each (about ten instructions a byte; `search` of a
    four-byte literal 254 bytes into a bytearray 4,434 instructions,
    CPython 3,074). Over bytes, and text matched as its ASCII bytes, that
    scan is `memchr` now (1,963).
  - `str.rfind` stepped back one candidate first byte at a time (2.48
    million instructions for `text.rfind("line 5 ")` over 200 KB whose
    match is near the start, CPython 0.83 million), and `bytes.rfind` used
    the reverse substring searcher, which has no vector prefilter. Both run
    the forward searcher over windows taken from the end now, 256 bytes and
    then four times larger each time, overlapping by the needle's length
    less one (134,000); one-byte needles use `memrchr`, and short
    haystacks a plain scan.
  - `BytesIO.tell()` and `seek(n)` took the full native methods (925 and
    1,119 instructions a call, CPython 340 and 459): an open `BytesIO`
    with nothing read ahead or written to flush is served by leaf halves
    now, `seek` for an absolute position not below zero (574 and 608).
    And every compiled `f.method(...)` of a native stream first tried the
    fused local-method call, which serves instances and containers only,
    and then found the stream's method past the slow loader's other lanes:
    other receivers decline the fused call at once now, and the loader
    reads a stream's cached method first (`BytesIO.write(b)` 968
    instructions to 889, `read(64)` 881 to 763, `tell()` 574 to 490;
    CPython 627, 545 and 340).
  - A `for` loop over a csv reader reached its native `__next__` through
    the interpreter on every row, since the reader may call Python (its
    input iterator, or `float` for the numeric quoting styles): 8,460
    instructions a row for a five-field line from a list, CPython 4,250.
    The reader has a leaf half now. It takes a line from a list or tuple
    iterator, or from a text stream that holds it in its buffer, when the
    line is one whole record. A line of plain and quoted fields is cut
    into its fields directly, with `memchr` finding each delimiter and
    closing quote, and any other line runs through the parser in place;
    the stream's line is consumed only once the record is read. Rows cost
    3,150 from a list, 3,810 for quoted fields (9,020 before, CPython
    4,590), 3,670 from a `StringIO` (9,020, CPython 5,000), and 3,890
    from a file (9,230, CPython 5,040).
  - The rows of `product`, `permutations`, `combinations` and
    `combinations_with_replacement` were built by cloning each item out of
    its pool through an iterator, which moves every object by way of the
    stack (126 instructions for a three-item row). Rows gather their items
    by address now and copy each into the tuple whole (85), so
    `list(combinations(range(8), 3))` costs 24,950 instructions on x86
    (27,250 before).
  - A `for` loop over `struct.iter_unpack("<I", b)` cost 1,100
    instructions a record (CPython 560). The iterator's leaf half read its
    slots under one borrow, cloned the format and buffer out, and then
    borrowed the slots again to move the offset; it reads and moves them
    under a single borrow now. And a dropped tuple was cleared slot by
    slot for the tuple free list before the list was found full, which a
    loop that only drops tuples keeps it: a full bucket takes nothing now,
    and a tuple of scalars is freed as it is (one holding objects still
    releases them last first, as CPython's tuple does). Records cost 900
    (756 on x86, 971 before).
  - `bytes.startswith` and `endswith` (and `bytearray`'s) went through
    the full method's arity and window checks on every call (922
    instructions for `ba.startswith(b"\x00\x01")`, CPython 600). One
    `bytes` or `bytearray` affix with no window runs as a leaf half now.
  - UTF-16 encoding of text that isn't all ASCII pushed each unit of
    `encode_utf16()` onto a growing vector, and decoding pushed each
    character of `char::decode_utf16` onto a `String`: 316,000
    instructions to encode `"héllo wörld " * 1000` (CPython 30,000),
    326,000 for 8,000 CJK characters (84,000), and 448,000 to decode the
    first (57,000). The encoder sizes its output exactly now (characters
    counted a lane of bytes at a time), spreads eight ASCII bytes into
    their units at once, and writes the rest from the UTF-8 directly; the
    decoder takes four ASCII units at once and writes each character's
    UTF-8 itself (176,000, 260,000 and 184,000). UTF-32 encoding sizes its
    output once too (251,000 to 205,000, CPython 32,000). CPython keeps
    such text as one or two bytes a character, so its codecs copy units
    where these decode UTF-8.
  - `with f.getbuffer() as v` (or any `with` over a `memoryview`) loaded
    `__enter__` and `__exit__` through the generic attribute path, which
    built a fresh method object and a bound method for each, and called
    them through the general native lanes: 7,700 instructions, CPython
    2,400. A view's methods are shared per name now, as a file's are, and
    `LOAD_SPECIAL` of a file or view leaves the type's method and the
    receiver for the call, in compiled code too (3,260; `getbuffer()`
    with its block 3,490, 8,490 before).
  - `zlib`, `bz2`, `lzma` and `compression.zstd` kept every compressor's
    and decompressor's native state in a table keyed by the handle on the
    instance, and never let one go: 100,000 `zlib.compressobj()` calls
    left 6.4 GB resident (CPython 11 MB), 100,000 `decompressobj()` calls
    1.7 GB, and 20,000 `BZ2Compressor()` 118 MB. The tables are one type
    now (`stdlib::handle_table`): the classes' instances let their state
    go as they die, and the states of any that died unseen (a subclass's,
    one on another thread) go when the table has doubled since its last
    sweep. The same loops peak at 9.5 to 27 MB, under CPython's 11 to
    29 MB. (A compiled regular expression's program is still kept for
    good, about 1 KB a distinct pattern: the matcher reads programs
    through `'static` references from a lock-free table.)
  - `hashlib` kept every hasher's state in a process-wide table it never
    pruned: 300,000 short-lived `sha256()` objects left 156 MB resident.
    A hasher's state goes with it now (9.6 MB). A method call on a hasher
    went through the dispatch loop's general native lanes (5,850
    instructions for `h.update(16 bytes)`, CPython 1,090); `update`,
    `digest` and `hexdigest` have leaf halves now (1,330), and
    `sha256(b"hello world").hexdigest()` costs 8,690 (10,220, CPython
    9,910). SHA-256, SHA-384 and SHA-512 run on `ring`, already linked
    for TLS, whose assembly takes the CPU's vector or SHA extensions:
    518 MB/s for SHA-256 on this Intel Mac, which has no SHA extensions
    (283 before, CPython's OpenSSL 563), and 743 for SHA-512 (530, 843).
    `ring`'s SHA-1 is slower than the portable one, so SHA-1 stays.
  - A `partial`'s fields were read through a thread-local holding their
    names even when the slot layout the call remembers answers without
    them; the remembered layout is tried first now (a few dozen
    instructions a call).
  - `f.readinto(b)` of a buffered binary file gave the read-ahead back to
    the descriptor (a seek), read `len(b)` bytes into a fresh vector with
    its own system call, and copied them over: 7,800 instructions a call
    for a 4,096-byte `bytearray` (CPython 2,300), where `read(4096)` is
    served from the read-ahead (2,500). A read of less than half the
    buffer goes through the read-ahead now, one `read(2)` refilling it a
    buffer at a time with the target borrowed only to copy each run, and
    a leaf half copies from the read-ahead when it holds the whole target
    (3,000; 2,200 into a `memoryview`, which cost 8,000).
  - `BytesIO.getvalue()` of an unchanged buffer returned its cached value
    after taking a guarded borrow of the stream's state, its buffer, and
    the cache each (730 instructions a call, CPython 350). The leaf half
    reads them through guard-free views first now (575).
  - A loop over a list of objects (instances, strings, tuples) that tier
    2 entered by OSR pinned each element in its activation's table, which
    holds them until the activation leaves: `for p in pts: pass` cost 290
    instructions an element where the frame JIT, which counts references
    instead, takes 39. Tier 2 declines such a loop now unless the loop
    itself has enough typed arithmetic or makes a typed Python call to
    repay the step (`richards`' `for t in tasks: t.run()` keeps it; a call
    that built the list doesn't count), as it already declined
    tuple-target loops. Over 512 instances, `t += p.x` costs 164
    instructions an element (550 before, CPython 325), `out.append(p)` 173
    (478, 233), `if p is not prev` 211 (468, 408) and `t += p.norm()` 396
    (495, 1,219); the `float_math` fixture runs 4% fewer instructions. The
    pins' reuse memo screens its entries by an identity tag too, so a miss
    reads no pins (a loop over 4,096 repeated instances in tier 2, 427 to
    331).
  - Every instance's death scanned the classes whose instances own native
    state (the compressors and hashers) once one had registered, which
    importing `zlib` or `hashlib` does: 52 instructions an instance. A
    per-class bit screens the scan now, and the class is read without a
    borrow (a dying instance has no other owner).
  - `obj in s` for an instance hashed by identity (a plain class's, its
    `__hash__` `object`'s) went through the leaf membership test's general
    path, which asked twice whether the item hashes natively and compared
    the found key out of line: 767 instructions a test in a loop over a
    set (CPython 282), 659 over a dict's keys. The hot path finds such an
    instance natively now, by its pointer hash and identity (443 and 342;
    a miss 568 to 327, CPython 233).
  - A `__hash__` of the usual shape, `return hash((self.a, self.b))` (a
    frozen dataclass's too), ran as a leaf plan that built the tuple, called
    `hash` through the general builtin lane and hashed the tuple: 2,077
    instructions for `hash(k)` (CPython 1,794). The plan translator fuses a
    `CALL` of the global `hash` on the tuple the instruction before built
    into one operation that hashes the items as the tuple would, with no
    tuple, when the callee is still the builtin (anything else, or an item
    whose hash could run code, declines to the full call). `hash(k)` costs
    1,380, a frozen dataclass's 1,238 (1,933, CPython 1,773); `k in s` 1,468
    (2,160, CPython 1,505), `d[k]` 1,778 (2,466, 1,530), `set(keys)` of 64
    such keys 1,533 a key (2,234, 1,349), and a dict of dataclass keys read
    with equal keys 3,397 (4,102, 2,669). A loop testing 64 such keys
    against a set costs 1,541 a key (3,007, CPython 1,449), the rest from
    leaving that loop to the frame JIT (see the loops over objects above).
  - A compiled leaf plan's read of a `__slots__` member ran every check of
    the split-dictionary read first, failed them, and then loaded the
    instance, its class and the site's entry again for the slot read. The
    entry's slot bit picks the slot read first now, on the values already
    loaded: about 38 instructions a read. A slotted class's `hash(k)` with
    `hash((s.x, s.y))` costs 1,326 (1,380, CPython 1,792); a dict read with
    an equal key, which runs `__eq__`'s four reads, 2,764 (2,976, 2,453);
    and the loop testing 64 keys against a set 1,428 a key (1,541, 1,407).
  - A dataclass's `__eq__` tests `other.__class__ is self.__class__`. A
    compiled leaf plan read each `__class__` through a helper that put a
    new reference to the class in the evaluation's scratch, then tested
    the two with another helper (about 290 instructions with the
    scratch's release). The translator fuses the two reads of locals and
    the test into one operation that compares the classes of two
    instances whose classes keep `object`'s `__class__`, and reads them as
    before otherwise. A dict read with an equal dataclass key costs 3,150
    (3,393, CPython 2,664), and `a == b` of two dataclasses 1,243 (CPython
    1,435).
  - A call of a `partial` with two or more stored arguments (one goes in
    the call's empty self slot instead) bound them through the general
    keyword binder, walking the partial's empty keyword dict, and took a
    scratch vector and built a four-slot buffer it used only on other
    paths: 1,807 instructions for `partial(g, 1, 2)(i)` (CPython 908). A
    call with no keywords that passes exactly the parameters binds them in
    order now, and the vector and buffer are made only where they're used
    (1,638; a partial with a stored keyword 1,849, CPython 2,038).
  - Exceptions printed and inspected took the generic paths:
    - `str(e)` and `repr(e)` built a bound method for the native
      `BaseException.__str__` and `__repr__` and called it through the
      full call machinery, and `f"{e}"` left the frame JIT for the
      interpreter. The class's native method is now remembered per class
      version and called with the instance. `str(e)` and `f"{e}"` compute
      the text in place when every argument's text is native (a string,
      a number, bytes, `None`), checking `KeyError` by class identity
      rather than by comparing names along the MRO.
    - A frame-JIT site reading `e.args`, `e.__context__` or another
      exception pseudo-slot reached its lane only after every other
      instance lane missed, and an unset slot's default walked the MRO.
      Such a site now reads the slot first, at its laid-out place, with
      the default remembered.

    Instructions per operation (CPython 3.14 in the last column):

    | Operation | Before | Now | CPython |
    |---|---|---|---|
    | `str(e)` | 2,347 | 1,003 | 440 |
    | `f"{e}"` | 2,198 | 658 | 866 |
    | `repr(e)` | 3,556 | 2,859 | 2,295 |
    | `e.args` | 663 | 336 | 424 |
    | `e.__context__`, unset | 869 | 352 | 412 |

    Two old faults went with it: a lone argument whose `__str__` raised
    gave `str(e)` its repr instead of raising, and `f"{e}"` of an
    argument with a lone surrogate came out as a private-use character.
  - Loops that unpack three or four items, and tier 2's dict loops, took
    the general steps:
    - `for a, b, c in zip(xs, ys, zs)` built (or refilled) a result
      tuple, then unpacked it through the generic helper, and `for a, b,
      c in rows` stepped the list and unpacked each row the same way. The
      frame JIT fused only `FOR_ITER` with an `UNPACK_SEQUENCE 2`. It now
      fuses three and four as well: a `zip` of plain sequences, or a list
      or tuple whose next item is an exact tuple of that size, writes the
      items straight onto the stack.
    - A tier-2 loop over a dict's int keys or values went through two
      helpers and the interpreter's dict step for each key. It now steps
      the dict in the scalar lane, with the same checks.

    Instructions per step:

    | Loop | Before | Now | CPython |
    |---|---|---|---|
    | `zip` of three lists | 753 | 280 | 370 |
    | a list of triples | 568 | 167 | 167 |
    | a dict's int keys, tier 2 | 281 | 130 | 130 |
  - A float's `e` and `g` formats formatted it twice: the shortest digits
    first, padded with zeros if they fit, then the exact digits when they
    didn't (any value with a long mantissa, `1234.5678`). The shortest try
    is for round values (`0.5`, `100.0`), whose exact digits sit on a
    rounding boundary the fast exact algorithm can't settle, so it's now
    made only for a value whose mantissa ends in many zero bits. A spec of
    a number no longer computes its `str` first (only the string
    presentation reads it), and the exponent's normalizing and the
    unsigned result's sign make no extra copies. `format(1234.5678, 'e')`
    takes 2,935 instructions (6,283, CPython 3,153), and `'g'` 2,884
    (4,817, CPython 2,459).
  - Every one-byte `bytes` result was a new allocation (CPython shares
    one object per byte value, `bytes([97]) is b"a"`), so splitting into
    short pieces allocated each one. Those objects are now shared as in
    CPython. A compiled `sep.join(parts)` of `bytes` went through the
    general call, which the dispatch takes for `join` because an
    arbitrary iterable may run code. A list or tuple argument now calls
    the native body, which reads the parts in place.
    `b"a b c d".split(b" ")` takes 1,596 instructions (2,078, CPython
    1,098), and `b" ".join([b, b])` 1,824 (2,146, CPython 1,307).
  - `obj[key]` of a plain instance whose class's `__getitem__` is a Python
    function called the method through the frame JIT's direct-call
    records, where `obj.__getitem__(key)` had its body lowered in line,
    and tier 2 took a loop with such a subscript and an `int` sum,
    calling the method through the interpreter's subscript. A subscript
    site now records the method it called. The frame JIT lowers it in
    line, as it lowers an operator method, under a guard on the class's
    version and with no guard on the key; the method's `NotImplemented`
    is a value like any other. Tier 2 counts such a subscript as a
    dynamic Python call when it weighs a loop's typed work. `seq[1]`
    takes 193 instructions (888, CPython 516), and `t += seq[1]` 237
    (1,376, CPython 699).
  - Tier 2 likewise took a loop that counted `if a < b` of instances with
    a Python `__lt__`, making each comparison through the interpreter's
    rich comparison (helper, callee guards, then the method), about 1,000
    instructions. A comparison at a site that has seen instance operands
    now counts as a dynamic Python call too, so such a loop runs in the
    frame JIT: 817 instructions a step (1,448, CPython 1,177).
  - `deque.rotate` found the deque's list, head and state counter through
    the guarded slot path, by name each time, where the end operations
    take them unguarded in one pass over the slot layout. It now takes
    them that way too: `d.rotate(1)` costs 636 instructions (982,
    CPython 542).
  - A property setter shared by several classes left compiled code at
    every store after the first class: the setter's own `self._p = v`
    took a `__slots__` member's store only through its site's cache, so
    an instance of another slotted class (or of one that also has a
    `__dict__`) declined, ran the setter as a frame, and finished the
    iteration interpreted. The everyday battery's `class_features` runs
    its case three times, each defining its classes afresh, so two runs
    in three went that way. A store the cache doesn't serve now takes
    the member's place when the class stores the name in a `__slots__`
    member by the default `__setattr__` (per class version), and the
    in-line `__getitem__` (above) falls back to the site's direct call,
    not to an exit, when its class guard fails. `class_features` takes
    479 million instructions (505). The fallback first ran its verdict
    for every declined store, a property's included, which cost the
    bench gate's `richards` 2% here and about 16% on CI's runners. It
    now looks for the name in the class's slot layout first, and a store
    it makes records the site's slot shortcut, so the next one takes the
    cached path: a property set `o.p = i` costs 1,192 instructions
    (1,362 before these changes).
  - Two more sites left compiled code on every run of a battery case: a
    `BUILD_STRING` of more than eight parts (`UUID.__str__`'s f-string
    has nine), and `urljoin`'s `segments[1:-1] = filter(None,
    segments[1:-1])`, whose `STORE_SLICE` took only a list or tuple. The
    compiled join now takes up to sixteen parts, and a slice store drains
    a `filter(None, ...)` or `filter(bool, ...)` over a plain list or
    tuple in place when its items' truth runs no code.
  - `for i, x in enumerate([a, b])` left compiled code at its end on
    every run (`_strptime` begins with such a loop): an `enumerate` only
    the stack held, over a temporary list only it held, declined to
    retire at its end, though a plain list cursor in the same position
    retires and frees its plain items. It now retires as that cursor
    does: a call of a function with that loop costs 3,342 instructions
    (4,904, CPython 2,658), and the battery's `datetime_time_ops` 1.5%
    fewer.
  - A keyword call of a native method cost two to three times its
    positional form (`x.to_bytes(2, byteorder="big")` 2,038 instructions,
    `x.to_bytes(2, "big")` 687). The compiled call's lane for a native
    callee now runs the body on its operands where they sit on the stack,
    as a positional call's does, and calls the body directly when the
    interpreter's dispatch would only end up there; a keyword half (the
    registered builtins that bind keywords by position) keeps each site's
    binding in a small per-thread memo instead of matching names on every
    call; and `to_bytes`, `from_bytes`, `str.rsplit` and `str.splitlines`
    have halves. `x.to_bytes(2, byteorder="big")` takes 1,313
    instructions (CPython 1,046), `s.splitlines(keepends=True)` 1,714
    (2,513, CPython 1,394), `sorted(xs, reverse=True)` 1,742 (1,989,
    CPython 2,153), and tier 2's `dict(a=1, b=2)` 1,542 (1,748), its check
    now ahead of the function binders that always declined it. Three
    differences from CPython turned up and are fixed: a list released its
    items first to last (CPython's `list_dealloc` goes last to first),
    `to_bytes` and `from_bytes` took `signed` positionally, and both
    ignored an unknown keyword.
  - `getattr(obj, name, default)` of a missing attribute took the full
    call on a module (7,015 instructions, CPython 1,039), which built and
    formatted the `AttributeError` it then dropped, and on a string or
    container (2,062 and 2,039), whose method lookup missed and declined.
    The compiled call's leaf now answers a module's miss with the default
    when the module has no `__getattr__` (885), and a string's or
    container's with it once the full path has recorded the miss for the
    class, as it already did for other built-in values (768 and 764);
    `hasattr` of a module takes the same answer. `int.bit_count`,
    `bytes.find` and `bytes.hex` became leaves too, and `b.hex(":")`
    writes its separator as it writes the digits.
  - `sum(xs)` of a list or tuple with floats declined the compiled call's
    leaf, which took only machine ints, and went through the full call,
    whose switch from the integer loop to the compensated float loop
    added through the generic binary operation: `sum([1.5, 2.5, 3.5])`
    cost 1,746 instructions (CPython 1,331). The leaf now falls back to
    the numeric sum, which runs no code, and the switch adds the float
    directly: 649.
  - `max(d, key=d.get)` and `sorted(xs, key=abs)` called their key per
    item through the full call (4,990 and 3,825 instructions, CPython
    3,072 and 2,770): a builtin or bound method the leaf registry vouches
    for (`abs`, `d.get`, `str.lower`) now computes the keys natively, and
    `min` and `max` take them when they're all ints, all floats or all
    strings (2,916 and 2,920). `types.SimpleNamespace(a=1, b=2)` took the
    full constructor (4,792, CPython 2,760) and now builds its dictionary
    from the keyword names as `dict(a=1, b=2)` does (2,300);
    `d.update(a=1, b=2)` stores the name objects through the leaf's
    insert (3,031 to 1,796, CPython 1,882).
  - `s.split()` on whitespace sized its list for a quarter of the text's
    length, so `"a b c d"` grew it twice, and allocated every field: a
    one-character field is now the shared string, as CPython's is (and
    as the separator split's already was), and a short string's list
    takes its fields' bound, half its length. `"-".join(s.split())` went
    from 1.44 times CPython's instructions to 1.27.
  - `operator.neg`, `pos`, `invert` and the six comparisons had no leaf
    halves (the arithmetic functions did), so `sorted(xs,
    key=operator.neg)` called the key per item through the full call:
    4,743 instructions against CPython's 2,891. A plain int or float now
    takes the native operation in place (2,930), and `operator.lt(i, 5)`
    costs 410 against 601. Float receivers join the leaf method table,
    so `x.is_integer()` and `x.as_integer_ratio()` run in place (568 to
    456, CPython 406).
  - Tier 2 loaded a global object (`type`, `int`, a module) through its
    helper at every use, about 40 instructions a load each iteration,
    though the helper pins one object per activation. The compiled code
    now keeps the pin it got for the rest of the run: `type(x) is int`
    in a tier-2 loop went from 693 instructions to 635.
  - Compiled code runs a local list's, dict's, set's or str's method in
    place through a kernel when it has one (`append`, `get`, `strip`),
    and otherwise took the fused method call, which decodes the call's
    instructions and finds the method again on every call. A method with
    a fast half (`sort`, `dict.pop(k, d)`, `str.encode`), `list.pop(i)`,
    and a body that's a leaf whole now go through the native method site
    instance methods use, the receiver's tag checked in line: on a short
    list `xs.sort()` went from 1,728 instructions to 1,377 (CPython
    1,298), `xs.pop(0)` from 1,484 to 1,237, and `d.pop(k, None)` from
    616 to 319. The sort itself skips the run stack (an allocation) for
    a list shorter than a minimum run, as CPython's does.
  - A native classmethod called through its class
    (`itertools.chain.from_iterable(xs)`) left compiled code for the
    interpreter on every call: the builtin lane admitted a bound native
    method only over an instance. A native function bound to a class now
    runs through the lane's full call, the class first:
    `list(chain.from_iterable(xs))` went from 6,280 instructions to 3,620
    (CPython 3,475).
  - `struct.iter_unpack` was three Python frames before the iterator
    existed, `list()` of it called its Python `__length_hint__` and found
    the native step again on every item, and its end ran the Python
    `__next__` just to raise `StopIteration`. A `bytes` or `bytearray`
    buffer's iterator is now built natively, the hint is native, the end
    raises natively, and `list()` of an iterator whose `__next__` has a
    native fast half calls the half in a loop: building one went from
    5,663 instructions to 1,463 (CPython 1,215), and `list()` of a
    two-record one from 18,602 to 8,284. A `str` buffer is now refused
    when the iterator is made, as CPython refuses it, not at its first
    step.
  - `itertools.zip_longest` had no step that runs no code, so each item
    copied the iterator's state (its sources' vector) to protect it from
    reentrant code. Over plain list and tuple cursors a step now reads
    each source's next item, or the fill value, in place, lets go of a
    source that finishes as the general step does (when releasing it
    runs nothing), and ends as it ends: `list(zip_longest(a, b))` of a
    three-item list and a one-item list went from 10,567 instructions to
    7,961 (CPython 4,403).
  - Importing a module decoded each code object's names through the
    process-wide name pool (a lock and a hash of the text) even when the
    module's other functions had decoded the same name (`self`), hashed
    each name's text again for the code's lookup table though the pooled
    string caches its hash, and checked every string constant's whole
    text for ASCII before finding its first non-name character (a
    docstring's first space). A module's names are now pooled once per
    module, a code object's names find their interned strings through a
    small memo keyed by the pooled name, the hashes come from the
    interned strings, and the constant check stops at its first non-name
    character: `import dataclasses`, `inspect`, `logging`, `json` and
    `typing` took 2.8% fewer instructions together (1.31 to 1.27 times
    CPython's). Registering a native builtin as a leaf also swept the
    whole registry for dead entries each time, which made a module's
    registrations quadratic (about 4,000 instructions each by the time
    `datetime` registers its own); the sweep now runs when the registry
    has doubled.
  - A scan of the idiom sweeps for sites where compiled code leaves for
    the interpreter on every iteration found four more. Set algebra
    (`a | b`) ran in the core loop's set lane, which didn't note its
    heap result, so the site compiled as a number site and left after
    every set; it notes it now (1,647 instructions to 1,487, CPython
    1,298). Iterating an `io.StringIO` left at `GET_ITER`, which knew
    only iterators and builtin sequences: an open file is now its own
    iterator there (8,658 to 7,522). `copy.deepcopy` of a plain tree and
    `Counter.most_common(n)` call native helpers that weren't
    registered as leaves, so each call left: registered, `deepcopy` of
    a small dict went from 9,819 to 4,265 (CPython 18,346) and
    `most_common(1)` from 7,547 to 2,690 (CPython 6,791).
  - A method whose first call from a site changes its class (a class
    attribute set lazily, as `string.Template`'s compiled pattern is)
    left that site without a method slot: the core loop's fused call
    took the calls after, and compiled code's method load, finding no
    slot, left for the interpreter on every call. The load now resolves
    a plain function by the class's own lookup and keeps it in the
    site's in-line cache: such a call went from 2,491 instructions to
    357 (CPython 654), and `Template.substitute(a=1, b=2, c=3)` from
    27,396 to 24,899.
  - A sixth idiom sweep (`target/mb/i6/i6.py`, 62 cases) ranked the
    next gaps. `sorted(xs, key=cmp_to_key(f))` made a key object per
    item and ran a Python `__lt__` per comparison; a sort whose key is
    the frozen `functools` key factory (an immutable class now, as
    CPython's `KeyWrapper` is) compares the items with `f(a, b) < 0`
    directly, a pure-leaf `f` in place: three items 33,160 instructions
    to 6,509 (CPython 8,470). A dict subclass's miss (`Counter`'s
    `c[w]`) left compiled code to call `__missing__`: the subscript's
    direct-call lane now calls a plain Python `__missing__` when a `str`
    or `int` key is settled absent, and the core loop marks the site so
    `c[w] += 1`, whose copies of `c` and `w` the lane writes out first,
    compiles with it (`Counter()` and nine increments 52,722 to 19,942,
    CPython 23,663; one miss 4,813 to 805, CPython 1,045).
  - `(k, v) in d.items()`, `v in d.values()` and `k in d.keys()` answer
    in compiled code when no comparison can run Python (1,773 to 689,
    CPython 860), and an unhashable key there raises `TypeError` as
    CPython does (it answered `False`). `zip(*rows)` and other builtin
    types called with a spread build in place instead of leaving at
    `CALL_FUNCTION_EX` (3,722 to 1,627, CPython 1,986). `list()` of
    `pairwise` or `batched` over a list or tuple takes the windows at
    once (eight items 8,657 to 5,300 and 9,085 to 5,137, CPython 4,681
    and 4,250), and `batched` steps such a source in place. `pairwise`,
    `batched` and `zip_longest` now step a finished list iterator to its
    end, so one the caller still holds sees no later appends, as in
    CPython (it returned them).
  - `list.extend()` and `set.update()` over a generator or an iterator
    class collected every item before adding any, so a generator that
    read the receiver saw it unchanged (`xs.extend(len(xs) for _ in
    range(3))` gave `[0, 0, 0]`, CPython `[0, 1, 2]`). They now add
    each item as it comes; a generator's lean resume moves each yield
    straight into the list, or into the set when it hashes with no code
    run, which is also faster: nine items 8,384 instructions to 7,820
    for `extend` and 11,962 to 8,523 for `update` (CPython 5,371 and
    6,402). A `functools.partial` over a builtin type with stored
    keywords (`partial(int, base=16)`) took the generic call; its
    keywords now fill the parameters they name for the type's native
    constructor, as a keyword call of the type does: 4,835 to 1,861
    (CPython 3,171). `list(map(f, xs))` with a leaf builtin `f`
    (`str.upper`, `abs`) resolves its body once instead of per item,
    steps a list or tuple source in one view, and an unbound method's
    receiver check takes an exact builtin value by its type's address
    (four words 7,561 to 6,654, CPython 4,066). `list()`, `tuple()`,
    `set()` and `sorted()` of an enum class whose metaclass iterates it
    with `enum`'s own `EnumType.__iter__` read the members from
    `_member_map_` in `_member_names_` order, as that generator yields
    them, instead of calling it and resuming the generator per member
    (none while a tracer or profiler would see it): `list(Color)` of
    two members 11,311 to 3,297 (CPython 5,731). A compiled loop's
    `GET_ITER` of such a class, which left for the interpreter, now
    takes `map(cls._member_map_.__getitem__, cls._member_names_)`, the
    same items read as lazily from the same live tables (a member added
    mid-loop is still seen), stepped in place: `for m in Color` over
    three members 11,362 to 5,932 (CPython 4,580). `len()` of a class
    whose metaclass `__len__` evaluates as a pure leaf runs it in place
    instead of through the builtin lane and a bound method: `len(Color)`
    3,260 to 2,127 (CPython 1,000).
  - A seventh sweep (`target/mb/i7/i7.py`, 58 stdlib calls) found
    native functions taking the general call. `math.prod` and
    `math.fsum` of a list or tuple of plain numbers have fast halves
    (`prod` of four ints 6,766 to 1,345, CPython 1,475), and the
    `unicodedata` functions, whose bodies only read the character
    database, are leaves (`category("a")` 3,772 to 790, CPython 755);
    their argument errors now read as CPython's. A `csv.reader` built
    its default dialect from fresh string keys every call: the keys are
    built once, and a reader with no dialect or format parameters shares
    one default dialect (15,112 to 5,665, CPython 3,631). A store into a
    `SimpleNamespace`'s attribute left compiled code: it goes into the
    namespace's dictionary in place (1,409 to 496, CPython 542).
  - A reader's row step has a leaf half, but a new reader declined it
    until its first row had run the full parser, and `list()` stops
    trying a fast half once it declines: every row of `list(csv.reader(
    lines))` took the full path, and the end raised through it. A new
    reader now starts with no row in progress, and the half steps a
    list's or tuple's iterator to its end itself: two rows 30,186 to
    16,881 (CPython 7,911). `os.fspath()` of a `pathlib` path whose
    class keeps `pathlib`'s own `__fspath__` and `__str__` returns its
    cached string in place (4,183 to 2,021, CPython 1,898). The
    `binascii` encoders and decoders, whose bodies run no code over a
    `bytes`, `bytearray` or `str` argument, took the general builtin call
    unless called with keywords: they have fast halves now, for keyword
    calls too (`b2a_base64(b)` 4,054 to 1,081, CPython 1,113;
    `base64.b64encode` 3,184 to 2,150 and `b64decode` 4,541 to 3,428,
    CPython 1,938 and 3,016).
  - A function made with a dict subclass's `__missing__` as its globals
    raises a gate under which every builtin lookup takes the slow path,
    and `annotationlib` makes one whenever it evaluates annotations with
    forward references (`typing.NamedTuple`, a dataclass's string
    annotations). The gate drops when the owners die, but only the full
    lookup counted toward pruning them, and only a finalizer drain
    pruned: a loop that ran its builtins through the fast paths kept the
    gate up for good, so defining one `NamedTuple` made every leaf call
    that reads a builtin take a frame (`hash(q)` with a Python
    `__hash__` 1,436 instructions to 2,964). The fast paths' gate now
    counts too, and every 1,024th ask prunes the owners nothing holds
    in place (letting one go only queues its finalizers): `hash(q)` in
    the protocol sweep 2,930 to 1,414 (CPython 1,066), a frozen
    dataclass's `hash(f)` 3,405 to 1,363 (CPython 1,755). An owner in a
    reference cycle still waits for the next collection.
  - An eighth sweep (`target/mb/i8/i8.py`, object-oriented idioms) found
    property setters that check their value first (`if v < -273: raise
    ValueError` before `self._c = v`) taking a frame on every store: the
    store's leaf lane took only the plain `self._x = value` shape. Any
    setter that is an effect leaf now runs in place through the general
    evaluation, its stores committed at the return (`t.c = i` 3,988 to
    1,405, CPython 1,916). A method load that misses on an instance tries
    a pure-leaf `__getattr__` in place, as an attribute read does. Such
    a hook is usually `return getattr(self._target, name)`, and leaf
    evaluation refused any call of `getattr`: it now admits it, since
    its leaf body answers only what runs no code (or a pure-leaf
    getter) and declines the rest. A wrapper's delegated `w.count(1)`
    went from 9,598 to 3,066 (CPython 2,001). A `TypedDict` class's
    metaclass sets `__call__ = dict`, and a type binds no receiver, so
    `TD(a=1)` is `dict(a=1)`; compiled code left the loop for it each
    call. A class whose metaclass's `__call__` is a builtin type is now
    called as that type (5,472 to 1,882, CPython 2,230).
  - A Python `__setitem__` can't run as a leaf (leaf evaluation buffers
    attribute stores but not item stores), so every store into a mapping
    wrapper took a frame: `c[k] = v` with `self.data[k] = v` as the
    method cost 3,414 instructions (CPython 1,083). A class whose
    `__setitem__` is exactly `self.<attr>[key] = value; return None`
    (`UserDict`'s, a wrapper's), or `self.<attr>[<i>][key] = value` for
    a small int (`ChainMap`'s `self.maps[0]`), now stores into that dict
    in place when the store runs no code (1,256; `UserDict` 1,257,
    CPython 1,012; a `ChainMap` 3,527 to 1,394, CPython 1,212).
    `x in SomeEnum` ran `EnumType.__contains__` in a frame (its `try`
    keeps it from being a leaf); when the metaclass keeps `enum`'s own
    method, the membership test now answers as it does, in place: a
    member of the class, else a scan of the class's value lists (a
    `Flag` class, whose `_missing_` runs, takes the call), and
    `SomeEnum[name]` reads the member map the same way, each verdict kept
    per class and metaclass version. `Color.RED in Color` 2,730 to 870
    (CPython 1,244); `Color["RED"]` 1,333 to 514 (CPython 612).
  - Arithmetic and comparisons over an instance of an `int` or `float`
    subclass (`IntEnum.A + 1`, `I(2) < 3`) left compiled code at every
    operator for the general path, about 3,500 instructions each
    (CPython about 400). When the class takes the operator's forward
    and reflected methods from its built-in base unchanged and defines
    no in-place one (a verdict kept per class version), CPython runs the
    base's own slot over the payload, so compiled code now runs the
    operator over the payloads through the numbers' own arms: `a + 1`
    3,528 to 497 (CPython 403), `a < 2` 3,439 to 537 (CPython 416).
    `IntFlag`'s own `|` and any Python override still take the call.
  - Text of `str`, `int` and `float` subclass instances took the general
    path. An f-string looked up and bound the base's `__format__` and
    called it through the full call path (about 3,000 instructions;
    CPython about 1,300), and `str()` repeated its lookups on each call.
    Two verdicts kept per class version now settle them. The first is
    whether `str(x)` is the payload's text: a `__str__` that is the
    base's own method stored in a Python class (`IntEnum`'s and
    `StrEnum`'s), or a number's `__str__` and `__repr__` both from the
    base. The second is whether `__format__` is the payload type's own.
    An enum member whose class keeps `enum`'s own `Enum.__str__` (and
    `Enum.__format__`) renders `Class.name` from its dict the same way
    (unless a tracer or profiler is watching). `str.join` reads `str`
    subclass items as their payloads, as CPython's join does, and `%`
    with bare `%s` conversions and the `!s` conversion that compiled
    `"%s-%s" % (a, b)` becomes take these texts too. `f"{I(5)}"` 3,855
    to 753 (CPython 1,475); `f"{StrEnum.A}"` 3,106 to 766 (CPython
    1,227); `str(I(5))` 2,743 to 765 (CPython 879);
    `f"{Color.RED}"` 14,818 to 1,447 (CPython 3,130); `str(Color.RED)`
    3,783 to 1,255 (CPython 1,942); `"-".join` of `StrEnum` members
    3,385 to 1,177 (CPython 1,185); `"%s" % StrEnum.A` 2,399 to 1,023
    (CPython 1,031).
  - Enum members as dict keys hashed through `Enum.__hash__`
    (`hash(self._name_)`), a leaf evaluation on every probe, and
    `member.name` and `member.value` called `enum.property.__get__`,
    which calls the getter. A member whose class keeps `enum`'s own
    `__hash__` now hashes its `_name_` in place. When the descriptor's
    class keeps `enum`'s own `__get__` and its getter is `Enum.name` or
    `Enum.value`, the read takes the member's `_name_` or `_value_` from
    its dict. Both decline while a tracer or profiler is watching. A
    function returning `d[member]` went from 1,896 to 1,337 (CPython
    1,437), one returning `member.name` from 2,798 to 1,798 (CPython
    1,556), and one returning `member.value` from 2,116 to 1,773 (CPython
    1,553).
  - `array.array` is a Python class whose item methods the `_struct`
    module serves natively, but its construction still ran the Python
    `__new__` (with `*rest` and `**kwargs` packed), `_setup` and a
    `**kwargs` `__init__`. `array.array("i")` cost 9,027 instructions
    (CPython 1,535). The class now has a pure constructor: for a numeric
    typecode, and a list of plain ints or floats it holds, the instance
    is laid out in place as `_setup` lays one out, while the class keeps
    its own `__new__` and `__init__` (and no tracer or profiler is
    watching). `array.array("i")` is now 1,704 instructions and
    `array.array("i", [1, 2, 3])` 3,080, down from 20,899 (CPython 3,039).
    `__new__`'s parameters are now positional-only, so
    `array.array("i", initializer=[1])` raises CPython's `TypeError`.
  - The enum member reads above found `_name_`, `_value_` and the
    descriptor's `fget` by scanning the dict's names, 181 instructions a
    name. They now use the names' hashes, computed once, and the
    positions they last had in a split layout. The interpreter's
    attribute path takes the same in-place read. A function returning
    `member.name` is now 1,569 (CPython 1,556), `member.value` 1,594
    (CPython 1,561), and `d[member]` 1,216 (CPython 1,434).
  - A csv reader keeps its state in its instance dict, and each row's
    fast step found five entries by hash (about 90 instructions each).
    It now reads them at the positions the constructor inserts them,
    checking the key there, so `next(reader)` went from 2,423 to 1,838
    (CPython 1,494). `list()` of an instance looked up `__len__` and
    `__length_hint__` on the class each time to decide what to probe;
    their absence is now remembered per class version.
  - `dataclasses.asdict` recursed through `_asdict_inner` in Python, a
    call, a `fields()` tuple and a `getattr` per field (24,387
    instructions for three fields, one a list; CPython 15,074). With
    the default `dict` factory, a tree of plain dataclass instances
    (fields read from their dicts, no descriptor of the name on the
    class), exact lists, tuples and dicts, and plain scalars now copies
    natively (`_weave_collections._asdict_plain`): 7,461. Any other value
    (a namedtuple, a set, an enum, a slots dataclass), a custom factory,
    or a watching tracer or profiler takes the Python copy.
  - `itertools.tee([1, 2, 3])` cost 38,843 instructions (CPython 2,478).
    Each branch ran the Python `_tee.__new__`, whose native core call
    left compiled code every time: a module builtin that the in-place
    builtin lane doesn't list runs through the interpreter. `tee` now
    builds the shared data object and its branches natively
    (`tee_native`, listed for the lane). Each branch is still a `_tee`
    instance, which can be weakly referenced as CPython's tee objects
    can, over a native core. `_tee.__next__` gained a leaf half that
    steps that core over the shared buffer, or a source whose step runs
    no code, in place. Creation went to 9,308, and draining two
    three-item branches from 66,691 to 28,744 (CPython 5,178).
    `math.comb` and `math.perm` of machine ints now multiply in 128-bit
    integers, falling back to big ints on overflow: `comb(10, 3)` went
    from 3,744 to 630 (CPython 683). `itertools.compress` over two
    sequences steps in place when its selectors are plain bools, ints
    or `None` (`list(compress(...))` of four items 8,123 to 6,207, CPython
    3,325). `bisect` calls a key that runs no code (an `itemgetter`) in
    place (6,951 to 4,119, CPython 2,340). `OrderedDict(pairs)` and
    `OrderedDict(d)` with `str` or `int` keys build in place.
  - `math.isqrt` of a machine int takes the float root's estimate and
    corrects it to the exact floor, where it went through big ints, and
    `math.gcd` folds machine words without collecting them first
    (`gcd(84, 36)` and `isqrt(1000)` together went from 1,689 to 1,194,
    CPython 1,160). `dict()` of a generator or iterator of pairs no longer
    allocates two throwaway globals dicts or copies its pairs into a
    second list, and sizes the dict once (`dict((k, v) for k, v in
    pairs)` of ten pairs went from 15,945 to 14,508, CPython 10,769).
  - `WeakKeyDictionary` and `WeakSet` lookups ran their Python methods,
    which make a `ref` of the key and probe the table through the
    reentrant path (weak references compare through their referents):
    `wkd[k]` cost 13,908 instructions (CPython 1,996), `k in weakset`
    12,930. `functools.singledispatch` looks its dispatch cache up this
    way on every call, so a dispatched call cost 19,575 (CPython 3,646).
    For a key that compares and hashes by identity (a class, a function,
    a plain instance), the entry is the stored live reference whose
    referent is the key itself. The tables' `__getitem__`, `get`,
    `__contains__`, a `__setitem__` of a present key and a `WeakSet.add`
    of a present item now find it natively. Other keys, and any lookup
    while a tracer or profiler watches, take the Python methods. `wkd[k]`
    went to 1,455, `weakset.add(x)` from 9,647 to 1,026, and a
    singledispatch call to 4,184. A `WeakValueDictionary` store builds a
    `KeyedRef` (a `ref` subclass with a `key` slot), and that ran its
    Python `__new__` and `__init__`. While the class keeps them, it is
    now built in place (`wvd[k] = v` 10,194 to 6,847, CPython 5,995).
  - A `threading.local` attribute store left compiled code every time:
    the interpreter stored it in place through the class's native
    `__setattr__` hook, but the compiled store helpers had no such arm.
    Both now do (`tl.x = i` 1,966 to 726, CPython 954). `SimpleQueue`'s
    native `put` and `get` found `_queue` and `_locked` by scanning the
    instance's names. They now use the names' hashes and remembered
    positions (`PyInstance::attr_get_memo`), and a put and get went from
    3,626 to 2,415 instructions in one run (CPython 945).
  - An adapter whose source is a `cycle` (`islice(cycle(xs), n)`) took
    the general step for every item, since only plain cursors, counters,
    repeaters and chains counted as sources whose step runs no code. A
    `cycle` over a plain cursor, or replaying its saved items, now does
    too: `list(islice(cycle("ab"), 5))` went from 12,154 to 9,882
    (CPython 4,806). A `defaultdict` miss filled natively looked
    `__missing__` up on the class each time to check that it is the
    native one. That check is now remembered per class version, and
    counting eleven words with `d[w] += 1` went from 19,473 to 17,291
    (CPython 15,140). `Struct.unpack` and `Struct.pack` read the
    instance's `_fmt` by scanning its names on every call. They now use
    the name's hash and remembered position (`Struct("<ihd").unpack(b)`
    from about 2,300 to about 1,700 instructions, CPython about 1,050;
    these runs are noisy). `random`'s native methods check that the
    instance holds no `_randbelow` or `getrandbits` of its own, which
    scanned all its names for each miss. The check now goes by the names'
    hashes (`randint` 1,063 to 958, CPython 2,494).
    `ContextVar.get` borrows the var's class state in place instead of
    cloning it through the receiver check (817 to 588, CPython 431).
  - `enumerate` over a `str` left compiled code once per loop: its end
    step only knew list, tuple and range cursors. `enumerate(s, 1)` was
    also declined by the `int(text, base)` constructor arm, which
    returned for any `[str, int]` call. Both now run in place
    (`for j, c in enumerate("abc", 1)` 3,511 to 2,108, CPython 2,286).
    `set.issubset`, `issuperset`, `isdisjoint`, `union`, `intersection`,
    `difference` and `symmetric_difference` with set arguments were
    dispatched by name through the interpreter (about 600 instructions a
    call). They now have leaf halves, and a union of several sets folds
    over their tables (`a.issubset(S)` 1,271 to 713, CPython 597;
    `S1.union(S2, {99})` 7,847 to 4,513, CPython 4,940). `set(s)` copies
    another set's table, and `dict.popitem`, `bytes.join`, `hex`, `oct`
    and `bin` run as leaves. An in-place `s |= t` of sets runs in compiled
    code (2,460 to 1,256, CPython 1,588), and `s &= t` hands back the
    replaced table whole instead of collecting its keys.
  - `list(map(max, a, b))` resolved its callback on every step; a map
    over two plain cursors now resolves it once (6,517 to 4,816, CPython
    3,978), and `max`/`min` of two ints or floats skip gathering a list
    (`max(x, y)` 389, CPython 635). A map over an instance with a native
    `__call__` (`map(itemgetter(0), pairs)`) runs its fast half per item.
    `itertools.product("ab", repeat=2)` left compiled code on every call
    because a `str` couldn't be a pure pool (11,091 to 5,929, CPython
    5,990).
  - `heapq`'s sifts took a guarded borrow of the list for every
    comparison and swap, each running the biased-guard protocol. Two
    native scalars are now compared and swapped under one view of the
    list (a push and a pop 2,120 to 1,860, CPython 1,863). `Counter(list)`
    counts a run of plain keys under one view of its dict with one change
    notice (13,061 to 11,699, CPython 11,090). `zip`'s bulk drain reads
    its cursors through views (`list(zip(*m))` 5,464 to 4,656, CPython
    4,118), and `zip_longest` builds rows of up to four sources in
    arrays.
  - `list(obj)` of an instance whose `__iter__` returns a native iterator
    stepped it through the general loop; it now drains under one borrow
    (`list(It(5))` 6,331 to 5,762, CPython 2,890, most of the rest being
    the `__iter__` frame). Pure `bytes` and `bytearray` methods (`upper`,
    `split`, `replace` and about thirty more) run as leaves when every
    operand is plain data (three calls 4,164 to 3,900). `BytesIO`'s
    `getvalue` and in-place writes read the buffer through views (on
    Linux 3,231 to 3,014 for a create, two writes and a `getvalue`).
    The leaf JIT's builtin calls copy their arguments once.
  - A class attribute read through an instance (`self.LIMIT`) went to
    the compiled code's slow attribute helper before the class memo
    answered it (1.38 times CPython for an int), and a module value was
    never memoized at all (`pathlib`'s `self.parser`, read several times
    in every path operation, 2.2 times). Modules, ranges, complex
    numbers and bytearrays are now memoized as plain values, and the
    fast helpers consult the memo once the field caches miss: both reads
    are about level with CPython (265 to 311 instructions, CPython about
    280). `list(enumerate(gen))` collects the generator as `list(gen)`
    does and numbers the items (8,264 against CPython's 5,893, from
    12,081). `sum`, `min`, `max`, `any`, `all`, `list` and `tuple` of an
    iterable the interpreter steps skip about fifty name comparisons in
    the call dispatcher, and a drain of an adapter over a generator no
    longer tries a pure step that can't succeed.
  - A method, staticmethod or classmethod read as a value through an
    instance (`cb = self.handle`) was never memoized, and the two
    wrappers' reads re-resolved the name each time, scanning the
    instance's attributes: a classmethod read cost 6,169 instructions
    (CPython 638) and a staticmethod's 2,432 (CPython 442). The class
    memo now keeps the class's own entry for these too and binds or
    unwraps it on each read: 717, 325, and a plain method read 1,280 to
    590 (CPython 642).
  - Every `list(xs)`, `tuple(xs)`, `dict(pairs)` or `set(xs)` of a list
    or tuple first scanned the registry of struct sequence types (about
    150 instructions); the core containers now skip it. `bool(x)` found
    its constructor arm after a dozen other classes' and now finds it
    first; `list("hello")` and `set("hello")` collect the characters
    directly (3,074 to 2,129 and 3,286 to 2,727, CPython 1,698 and
    1,789); `dict.fromkeys(range(n))` builds in place where it left
    compiled code on every call (8,543 to 2,901, CPython 3,353); and
    `xs.clear()` of plain items runs as a leaf. `list.index(x, start)`
    with int bounds scans natively (1,957 to 833, CPython 1,515).
  - `collections.deque` was 7 to 8 times CPython in several everyday
    shapes. `list(dq)` of 20 items stepped a Python-level iterator per
    item (19,887 instructions, CPython 2,420); a deque iterator's rest is
    now copied at once, and its `__next__` has a leaf half (7,863). A
    bounded `dq.extend((a, b, c))` left compiled code on every call: a
    native method of a class written in Python, with a name the call
    dispatcher handles (`extend`), had no in-place lane on a plain
    instance. It now takes the dispatcher's path in place (6,631 to
    3,404, CPython 924). `OrderedDict` equality compares plain keys'
    order natively (still 7 times CPython: its `__eq__` is a Python method
    that isn't a leaf, so the comparison leaves compiled code).
    `key in chainmap` left compiled code at every test, though
    `ChainMap.__contains__` is native; over exact dicts it is now decided
    in place (3,887 to 983, CPython 1,550). `itertools.chain`'s bulk drain
    takes `str` sources (`list(chain([1], (2,), "ab"))` 7,749 to 4,611,
    CPython 4,125).
  - `functools.wraps` ran `update_wrapper`'s Python loop of `getattr`
    and `setattr` calls on function objects (44,019 instructions, CPython
    14,595). For two plain functions and the default attribute lists the
    same steps now run natively (30,254). A function's lazily planted
    `__name__` and `__qualname__`, and a generator's names, are interned
    through the per-code-name memo instead of hashing the text each
    time.
  - A list iterator that ran out swapped in a freshly allocated empty
    list to detach from its source, and freed it when the iterator died,
    so every loop over a list paid an allocation at its end. Exhausted
    list and reverse iterators now share one empty store per thread.
    The frame JIT's step retires a loop's own exhausted list cursor
    without its general helper, and tier 2 builds list and tuple cursors
    directly (a loop over an empty list 870 to 557 instructions, CPython
    438; over a two-item tuple 818 to 693, CPython 591).
  - `for i, (x, y) in enumerate(zip(xs, ys))` built an `(i, pair)`
    tuple per item and unpacked it twice, because the fused pair step
    only knew `enumerate` over a sequence. It now steps `enumerate` over
    any native adapter, handing over the index and the adapter's item,
    and unpacking a `zip` result the adapter still holds skips the tuple
    recycler (a 100-item loop 123,095 to 76,757 instructions, CPython
    98,531). `str.split` by a separator of two to sixteen bytes scans
    for its first byte with `memchr` instead of setting up the two-way
    searcher (`s.split(", ")` 3,310 to 2,519, CPython 2,527).
  - A call that spreads arguments, `f(a, *rest)`, compiles to
    `BUILD_LIST`, `LIST_EXTEND` and `LIST_TO_TUPLE`. The frame JIT now
    fuses the last two into one helper that builds the tuple from the
    list's items and an exact tuple or list in a single allocation, and
    such a list is no longer registered with the collector, since only
    the stack holds it. A `**kwargs` dict that is only read (a truth
    test, `in`, a loop, `len`, `get`, `pop`) also skips registration.
    Thirty spread calls fell from 72,635 to 64,227 instructions (CPython
    58,488), thirty keyword calls from 74,482 to 70,957 (CPython 62,013).
  - `getattr`, `hasattr` and `attrgetter` declined their fast half for
    any attribute the class supplies through a descriptor, so a
    `__slots__` member went through the full lookup, about four layers
    and five class lookups deep (`getattr(obj, "a", None)` 4,191
    instructions, CPython 515; `list(map(attrgetter("a"), objs))` over 50
    slotted objects 204,564, CPython 20,214). The fast half now reads a
    slot member directly, giving the default for an unset one when no
    `__getattr__` could answer, and remembers per class version and name
    that the class supplies nothing or a slot, which skips the class
    lookup on later reads of any instance (`getattr` of a slot 719,
    `hasattr` 757, CPython 610 and 590; the 50-object map 40,941, CPython
    20,485; over plain objects 40,315 to 37,547).
  - That memo kept a reference to each name in a `RefCell`ed vector, so
    a probe cost about 70 instructions. Its entries are now plain words
    in the thread's static block, keyed by the class version and the
    name's bytes (names of up to 16 bytes), and a probe costs about 50;
    `attrgetter`'s fast half also reads its name without cloning the
    getter's tuple (the 50-object map over plain objects 37,072 to
    32,872 instructions under callgrind).
  - Iterating an object that defines only `__getitem__` (the legacy
    sequence protocol) goes through the frozen `_seqtools._SeqIter`,
    whose `__next__` catches `IndexError`, so every item ran two full
    Python frames (3,917 instructions an item, CPython 801). The
    frameless iterator step now recognizes that class, unchanged since
    it was made, and evaluates the sequence's `__getitem__` as a pure
    leaf with the index, ending the loop at its bare `raise IndexError`
    or `raise StopIteration` and dropping the sequence as CPython's
    iterator does (1,311 an item).
  - Sorting objects by a Python `__lt__` ran each comparison as a full
    call (about 3,000 instructions, twice CPython's), because the
    frameless evaluation declined: it read `__slots__` members only
    through the interpreter's specialized cache, which a body the frame
    JIT runs never fills, and it couldn't compare tuples (`return
    (self.x, self.y) < (o.x, o.y)`). Its attribute fallback now reads a
    slot member directly, and its comparison takes two tuples of scalars
    and strings item by item as CPython does, declining for anything else
    (sorting 40 slotted objects 2.31 to 1.11 times CPython; by a tuple
    key 2.01 to 1.06; `min` 2.01 to 1.40).
  - A read that a class's pure `__getattr__` answers (`return
    self.d.get(k, 0)`) walked the slow path's whole chain of site memos
    before reaching the hook, then looked `__getattr__` up along the MRO
    (about 2,100 instructions a read, twice CPython's). The hook is now
    found once per class version, and a site the hook answered marks the
    class version so its next miss tries the hook first, which still
    checks that the default lookup misses (2.09 to 1.50 times CPython).
  - A frameless `__hash__` returning `hash(self.a)` called the builtin
    through the general native-call path. A leaf plan already fused
    `hash((a, b))`; its call of the builtin `hash` with one argument that
    hashes natively now computes the hash in place, in both the plan's
    interpreter and its compiled form (`set()` of 50 such objects 2.12 to
    1.77 times CPython; a dict comprehension keyed by them 1.51 to 1.30).
  - `list(g)` of an `itertools.groupby` group stepped the grouper one
    item at a time through the adapter dispatch (about 250 instructions an
    item). A group of a key-function-free `groupby` over a plain list or
    tuple now drains in one loop, leaving the next group's first item as
    the groupby's current value, as the item-by-item steps leave it
    (`[(k, len(list(g))) for k, g in groupby(xs)]` over 50 items 1.99 to
    1.68 times CPython).
  - A loop over a descending range stepped through the general helpers:
    the frame JIT's in-place step took only positive steps, and tier 2's
    opaque-iterator step had no range case. Both now step a range either
    way (`for i in reversed(range(50))` 1.61 to 0.96 times CPython;
    `for i in range(49, -1, -1)`, which tier 2 doesn't count natively,
    3.00 to 1.65). A frameless evaluation also raises an int to a power
    below 64 (`min(xs, key=lambda x: (x - 25) ** 2)` declined to a full
    call for every item: 2.07 to 0.62).
  - `format(obj, spec)` and an f-string's `{obj:spec}` called a class's
    Python `__format__` through a bound method and a frame (about 10
    allocations a call). A warm pure-leaf `__format__` now runs frameless,
    found once per class version, and `format()`'s own fast half counts as
    pure, so a body that formats a field (`return format(self.v, spec)`)
    qualifies (`f"{p:>4}"` 1.67 to 1.18 times CPython).
  - The fast halves of `round`, `pow`, `repr`, `hex`, `oct` and `bin`,
    which take only native numbers or strings, now count as pure, and a
    frameless evaluation adds two strings (a new string it holds), so
    callbacks using them no longer decline to a full call per item
    (`sorted(xs, key=lambda x: round(x, 1))` 1.04 to 0.77 times CPython;
    `min(xs, key=lambda x: pow(x - 25, 2))` 1.69 to 1.00; `map(lambda x:
    hex(x)[2:], xs)` 1.88 to 1.32; `map(lambda x: repr(x) + "!", xs)`
    1.61 to 1.14).
  - The `str` methods the leaf table registers as opaque (`count`,
    `zfill`, `title`, `rjust`, `partition`, `index`, the `is...` tests and
    the rest) read their immutable receiver and run no code, but the
    frameless evaluator's purity test rejected the kind, so a callback
    calling one declined to a full call per item. On an exact `str`
    receiver they now count as pure, as do the fast halves of the `bytes`
    methods (`map(lambda s: s.zfill(8), ws)` 2.05 to 1.38 times CPython;
    `sorted(ws, key=lambda w: w.count("a"))` 2.11 to 1.37).
  - Widening that exposed an older fault: a frameless evaluation's
    subscript returned a pointer into a container the evaluation had
    built itself, so `return s.split(".")[0]` read the item after the
    list was freed (a wrong result after warm-up, then a crash). An item
    of a container the evaluation holds is now held too.
  - `list(zip(*rows))` over four to eight lists built each tuple through
    an intermediate vector; it now fills the tuple's own allocation
    directly (`list(zip(*m))` of an 8x8 matrix 1.64 to 1.19 times
    CPython).
  - `list(chain(gen, gen))` resumed each generator once an item through
    the adapter's general step (about 1,500 instructions an item, 3.5
    times CPython), while `list(gen)` folds a generator's yields straight
    into the list. A chain being drained now drains a generator source
    the same way, whole, then moves on as a source's end moves it (0.90
    times CPython); a raise leaves the generator active, as stepping it
    would.
  - `list(islice(gen, n))` took each item through the adapter's general
    step, which snapshots and writes back its state every item. Draining
    one over a generator now steps the generator in a row with the state
    read and written back once (the skipped items first, then the stop
    bound, as before), 3.32 to 1.84 times CPython; the rest is the
    generator's resume per item.
  - `list(zip(gen_a, gen_b))` likewise steps each row's sources in order,
    stopping at the first source's end with that row's earlier items
    dropped as CPython drops them, instead of the adapter's general step
    per row (2.74 to 2.02 times CPython).
  - Compiled code raised a dict's missing-key `KeyError` in place, but an
    index out of range (`xs[0]` of an empty list) left for the
    interpreter to raise. An exact list's, tuple's or ASCII string's
    `IndexError` is now raised in place too, with CPython's message
    (`try: L[0] except IndexError: pass` 2.27 to 1.44 times CPython).
  - `int.as_integer_ratio`, `conjugate` and `is_integer` join the leaf
    method table, and the opaque and fast-half methods of exact `int` and
    `float` receivers count as pure, so `statistics`' `_exact_ratio`
    (`try: return x.as_integer_ratio()`) runs frameless for each item
    (`statistics.mean` of 20 ints 2.15 to 1.84 times CPython).
  - An exception unwinding through calls leaves each activation's spine
    shell and locals vector with its traceback entry, and nothing reused
    them: every level of every such raise allocated both (the vector grown
    from empty) and freed them with the traceback. The traceback entry
    that last holds a departed activation's shell now releases its values
    as before and keeps the emptied shell and vector in a per-thread spare
    list, walking the departed callers it was the last hold on, and the
    next spine shells and inline activations take them (a raise through
    six frames caught and dropped: 30 allocations to 12, 21,970 to 20,284
    instructions).
  - A compiled loop over `filter(None, gen)` (or `filter(bool, gen)`)
    stepped the generator through the core loop's lane and four layers of
    general steps, about 1,640 instructions an item. The frame JIT's
    adapter step now resumes the generator by its native code where it
    stands and tests each item's truth natively (a class instance's
    through its frameless `__bool__` or `__len__`); an item whose truth
    would run code goes back ahead of the generator, the adapter's source
    becoming a `chain` of the two, for the general step to test. `chain`,
    `filter` and `islice` over a generator also skip the three adapter
    steps that can't take them (50 items: `filter` 3.40 to 1.73 times
    CPython, `chain` of two generators 2.37 to 2.11, `islice` 2.50 to
    2.01).
  - An attribute store on an instance whose class has a Python
    `__setattr__` (or a `property` whose Python setter doesn't evaluate
    frameless) left compiled code for the core loop, which ran the hook's
    body interpreted as an inline activation. The frame JIT's setter
    helper now calls the function directly, as the property getter and
    operator lanes do, on the store's own slots (`f(recv, name, value)`),
    and drops its result; the core loop drops a result it settles (the
    new `MethodOp::Store`). A store in a body inlined into its caller's
    code keeps the exit. (`o.x = v` through `object.__setattr__` 2.25 to
    0.99 times CPython, `super().__setattr__` 1.93 to 1.22,
    `self.__dict__[k] = v` 2.99 to 1.56.)
  - An item store into an instance whose class's `__setitem__` is a
    Python function took the same exit; a declined `STORE_SUBSCR` now
    calls the method directly too, on the store's slots
    (`f(cont, key, value)`), its result dropped as the setter's is
    (`c[k] = v` through a Python `__setitem__` that stores into a dict
    attribute 3.20 to 1.86 times CPython, a `dict` subclass's
    `super().__setitem__` 1.82 to 1.03, `ChainMap` 1.28 to 1.08).
  - A truth test (`if obj:`, `while`, `and`/`or`) of an instance whose
    class decides its truth with a Python `__bool__` or `__len__` that
    doesn't evaluate frameless left compiled code for the general call.
    The truth helpers now call the method directly where nothing below
    the value is virtual, taking the result as the protocol does (an
    exact `bool` from `__bool__`, a length from `__len__`, with CPython's
    errors otherwise; the new `MethodOp::Truth` settles a result the core
    loop finishes) (`if obj:` through a `__bool__` that counts its calls
    4.70 to 0.71 times CPython).
  - `x in obj` (and `not in`) through a Python `__contains__` and
    `del obj[k]` through a Python `__delitem__` took the same exits. The
    frame JIT now calls both directly where the operands are on the stack
    and nothing below them is virtual: `__contains__`'s answer is taken
    as a `bool`, or through `obj_truthy` with the frame synced (the new
    `MethodOp::Contains` settles one the core loop finishes), and
    `__delitem__`'s result is dropped (`in` 2.13 to 1.33 times CPython,
    `del` 2.85 to 1.11). The interpreter took an answer's truth without
    its `__bool__` (`x in obj` was true for an answer whose `__bool__`
    says false); it now uses `obj_truthy`, as CPython's
    `PyObject_IsTrue`.
  - `len(obj)` of an instance whose class's `__len__` is a Python
    function that doesn't evaluate frameless went through the general
    call. The builtin's call site now calls the method directly, its
    slot taking the method, and takes the result as `len()` does (the
    new `MethodOp::Len` settles one the core loop finishes) (2.79 to
    1.18 times CPython). `len()` also accepts an `int` subclass from
    `__len__`, as CPython does, and names the class in its error.
  - An attribute store through a data descriptor other than a `property`
    (a validating field descriptor's Python `__set__`) took the store's
    exit too. The setter helper now finds such a descriptor on the class
    and calls its `__set__(descriptor, obj, value)` directly on the
    store's slots, as it calls a setter (a `__set__` that checks
    `isinstance` and stores with `setattr` 4.59 to 1.93 times CPython).
  - An augmented assignment on an instance whose class has a Python
    in-place method (`x += v` through `__iadd__`) left compiled code at
    every run: the operator lane took only classes lacking one, and the
    full handler never marked the site as one that sees instances, so it
    compiled as a numeric site. The full handler now marks such sites,
    and the operator lane calls the in-place method directly; a
    `NotImplemented` goes on to the regular operator with the frame
    synced (the new `MethodOp::Inplace` carries the operands for a call
    the core loop finishes) (`x += 1` through an `__iadd__` that counts
    4.41 to 1.32 times CPython).
  - `set.add` of an instance whose class's Python `__hash__` evaluates
    frameless declined the method's kernel and went through the general
    call, which hashed it the same way several layers down. The kernel's
    site now hashes it with the frameless evaluation and adds it on an
    exact miss (a stored key of equal hash that isn't the same object
    would need `__eq__`: declined), the computed hash going in with it
    (`s.add(k)` for a `__hash__` returning `hash(self.key())` 1.94 to
    1.00 times CPython).
  - `dict.get` of such a key takes the same path: the entry that is the
    same object, or the default when no stored key could equal it
    (`d.get(k)` 1.86 to 0.89 times CPython).
  - An f-string field of an instance whose class's Python `__format__`
    doesn't evaluate frameless went through the general call. A declined
    `FORMAT_VALUE` now calls the method directly on the field's slots
    (an empty spec when there is none) and takes its result as
    `PyObject_Format` does (the new `MethodOp::Format`) (`f"{k}"`
    through a `__format__` that calls a method 1.63 to 0.73 times
    CPython). The general path rendered a `str` subclass result as its
    repr (`"'subz'"`); it now takes the text.
  - `str(obj)` of an instance whose class's Python `__str__` doesn't
    evaluate frameless went through the general constructor call. The
    call site now calls the method directly, the type's slot taking it,
    and takes the result as `str()` does (the new `MethodOp::Str`); a
    warm pure-leaf `__str__` keeps its frameless path (`str(k)` through a
    `__str__` that calls a method 1.34 to 0.73 times CPython).
  - A read that a class's frameless `__getattr__` answered went straight
    to the hook again only when the receiver was a local; one on the
    stack (a global, an attribute chain, a call's result) took the whole
    miss detection first. The stack receiver's slow read now tries the
    site's hook memo first, as the local's does (a proxy's `p.a` through
    `__getattr__` 1.43 to 1.13 times CPython).
  - A `bytes` iterator feeding a native adapter (`map`, `filter`, `zip`)
    took the general checked step for each item, the dictionary
    iteration guard included; it now takes the plain cursors' in-place
    step, as its `pure_ready` already promised (`urllib.parse.quote`,
    whose drain is `map(quoter, bs)`, 3.6% fewer instructions).
  - A callable instance (its class's Python `__call__`) as a native
    adapter's callback (`map(adder, xs)`, a `filter` predicate) took the
    general call for each item, which built a bound `__call__`. The
    callback now calls the class's function over the instance and the
    item, frameless when it is a pure leaf (`list(map(adder, range(20)))`
    2.30 to 1.31 times CPython, an `__call__` that counts 3.10 to 2.50).
  - Compiled `repr(obj)` and f-string `!r` and `!s` conversions of an
    instance whose class's `__repr__` or `__str__` is a Python function
    took the general call, as `str(obj)` did. They now call the method
    directly, as the `len(obj)` and `str(obj)` lanes do (`repr(k)` 1.16 to
    0.75 times CPython, a frameless `__repr__` 1.76 to 1.14, `f"{a!r}"`
    1.66 to 0.78). The `str(obj)` lane had sent an enum member to its
    `Enum.__str__` (0.87 to 1.24); these lanes now take the text the
    general call finds natively first, an enum member's, a number
    subclass's, or a `Decimal`'s (`str(Color.RED)` 0.62, `repr(Decimal)`
    1.10 to 0.92, `f"{d!r}"` 2.05 to 0.86).
  - `k in d` and `k in s` of an instance whose class's `__hash__` and
    `__eq__` both evaluate frameless settled in place only when the
    stored key was the same object. An equal but distinct key made each
    of three in-place tests hash it and decline before the general path
    hashed it a fourth time. The in-place test now compares a stored key
    of the same hash with the frameless `__eq__` too, as the subscript's
    probe does, and so does compiled `d.get(k)` (`k in d` 2.81 to 1.12
    times CPython, `k in s` 2.99 to 1.14, `d.get(k)` 1.90 to 1.08).
  - `template % args` whose conversions are all bare `%s`, over plain
    instances (with `str` and `int` arguments beside them), went through
    the general `%` engine, which runs each conversion through the full
    spec formatter, after two fast paths that decline instances. Such a
    template now renders in one pass, each instance's text as the engine's
    `%s` takes it (its `__str__` frameless when a pure leaf), and anything
    else (a count that doesn't match, a tuple subclass, a width) still
    goes to the engine (`"%s" % k` 2.72 to 1.42 times CPython, with a
    `__str__` that formats 2.53 to 1.90).
  - Compiled `d[k]` of an instance key whose class's `__hash__`
    evaluates frameless took the general subscript in place, which probes
    the table through the reentrant path. The in-place subscript now
    reads it with the frameless hash, matching a stored key as itself or
    by a frameless `__eq__`, and leaves a miss and anything else to the
    general path (`d[k]` 1.32 to 1.16 times CPython, an equal key with a
    frameless `__eq__` 1.35 to 1.18, one with a full `__eq__` 1.21 to
    1.14).
  - `str(obj)`, `f"{obj}"`, `f"{obj!s}"` and `"%s" % obj` of an instance
    whose class defines only a Python `__repr__` took the general call,
    since the direct lanes looked only for a Python `__str__`. They now
    call the `__repr__` that `object.__str__` calls (an empty-spec
    `f"{obj}"` through `object.__format__`'s `str(obj)`), its result
    checked as `__str__`'s, and the frameless `str()` path evaluates a
    pure-leaf `__repr__` too (`str(q)` 1.85 to 0.86 times CPython,
    `f"{q}"` 1.96 to 0.74, a frameless `__repr__` 2.35 to 1.49, `"%s" % q`
    1.60 to 1.46). A non-string result's TypeError now says `__str__`, as
    CPython's does.
  - `mc(obj)` of an `operator.methodcaller` whose method is a Python
    function of `obj`'s plain class ran the native `__call__`, which made
    a full call of the method from native code. A compiled call site now
    lays the call out as `obj.name(*args)` (up to two stored arguments)
    and calls the method directly, and a native adapter's callback calls
    it over the item and the stored arguments, frameless when a pure leaf
    (`mc(q)` 2.21 to 1.65 times CPython, `list(map(mc, qs))` 3.08 to
    2.60).
  - A compiled loop that stores a pair whole (`for t in enumerate(xs)`,
    `for kv in d.items()`, `for t in zip(xs, ys)`) built a tuple a step
    and released the last one through the store's helper and the tuple
    free list, about 370 instructions an item, twice CPython's. The
    `FOR_ITER` now refills the local's previous pair in place when the
    local holds it alone and its items release without running anything,
    as CPython's free list would hand the same allocation back (a tuple
    counted once checked in line first, so a list of pairs' loop doesn't
    call the helper). `for t in enumerate(xs)` went from 2.09 to 0.90
    times CPython, `for kv in d.items()` 2.26 to 1.07 and `for t in
    zip(xs, ys)` 1.44 to 1.09; other loops are within a few instructions.
  - A compiled `d[i]` of an exact dict missing an int key left compiled
    code at every miss: the helper that raises a missing key's `KeyError`
    in place took an int key for a sequence index and gave up on any
    other container. A dict's int key now reaches its own check, so the
    frame's handler catches the miss in compiled code (`try: d[i] except
    KeyError` 1.95 to 1.40 times CPython).
  - A tier-2 comparison of two tuples (or strings, or numbers the typed
    lanes don't hold) went through the interpreter's rich comparison and
    then rechecked every guard the loop depends on, since Python code
    could have run. A comparison no Python code answers (see
    `plain_compare`) is now settled off the borrowed operands with no
    guard rechecked, as tier 2's leaf binary operations are, and a pair or
    triple it builds goes into a fixed-size allocation (`(i, i) == (i,
    i)` in a loop 1.57 to 1.19 times CPython).
  - A keyword call of a `**kwargs` function probed the dictionary for
    each keyword it collected, through a borrow of the dictionary's cell,
    and the interpreter's frameless path allocated and freed a new
    dictionary each call. A call's keyword names are distinct (the
    compiler rejects a repeat), so each is now appended without a probe,
    through the one handle the call holds, and the frameless path reuses
    the spare dictionary tier 2's keyword calls keep when the callee can't
    let it escape (`f(a=1, b=2)` of `def f(**k)` 1.63 to 1.42 times
    CPython, five keywords 1.48 to 1.29).
  - A tier-2 `type(x)` cloned the pinned `type`, staged its argument in
    an owned four-slot array and went through the native constructors'
    dispatch before pinning the class. It now reads the argument's class
    off the borrowed pin (`type(i) is int` in a loop 1.57 to 0.92 times
    CPython).
  - Every list and dict a program builds is registered with the cycle
    collector's deferred set, which first reaps up to two dead
    predecessors at its tail. That check ran as a reversed range loop, a
    third of the registration's cost; unrolled, a build saves about 22
    instructions (`[0] * 8` in a loop 1.20 to 1.16 times CPython).
  - A compiled construction of a class whose `__init__` runs on a frame
    of its own (one that calls `super().__init__`, say) first tried the
    frameless paths on every call: the arguments' defaults counted, the
    store-only shape and the leaf verdict asked again, about 175
    instructions, though the class's plan had already found no store-only
    shape and the code no leaf (verdicts that don't turn for the class's
    version). Those attempts are now skipped (`R(i)` whose `__init__` calls
    `super().__init__(x, 1)` 1.40 to 1.32 times CPython).
  - A tier-2 `len(dq)` of a deque looked up the class's `__len__`, asked
    the builtin's leaf verdict and called it, and the builtin then read
    the length through the same direct operation the deque's methods use.
    A deque's own `__len__` (recognized by identity, as this thread's
    `collections` module registered it) now reads the length directly
    (`append`, `len(dq)`, `popleft` in a loop 1.32 to 1.15 times CPython).
  - A compiled call of a leaf builtin initialized a four-object scratch
    array on every call, used only when the callee is a bound method of
    the builtin or an instance whose native `__call__` it is. It's now
    left uninitialized until an arm writes it (about five instructions a
    call, `next(iter(xs), None)` 1.26 to 1.25 times CPython).
  - `str(obj)` of a plain class's instance asked whether it was a
    number subclass's or an enum member's first, about 60 instructions of
    class verdicts. A number's text needs a native payload and an enum
    member's class a metaclass of its own, so a plain class's instance
    (no payload, a `type` metaclass) now asks neither.
  - A compiled `str(obj)` whose `__str__` (or the `__repr__` that
    `object.__str__` calls) is a warm pure leaf left it to the type call's
    frameless path, which looks the method and the leaf verdict up again,
    and `repr(obj)` and `len(obj)` called such a leaf directly as an
    activation. All three now evaluate it in place, as the f-string lanes
    do, the result checked as each protocol checks it (`str(q)` 1.44 to
    1.04 times CPython, `str()` of a repr-only class 1.46 to 1.07,
    `repr(r)` 1.14 to 0.90, `"".join(str(q) for q in qs)` 1.42 to 1.20).
  - The other askers of the enum-member verdict (`"%s" % obj` and the
    general `str()` path ask it twice an operand) now skip it for a plain
    class too, the metaclass check moved into the verdict itself (`"%s" %
    q` about 70 instructions fewer).
  - A unary operator (`-x`, `+x`, `~x`) on an instance left compiled
    code at every run, and `abs(obj)` went through the builtin's general
    call. The full handler now marks unary sites that see instances,
    where the frame JIT puts the operand on the stack and calls the
    class's Python `__neg__`, `__pos__` or `__invert__` directly, and
    `abs()` joins the `len()` and `repr()` lane (a warm pure leaf
    evaluated in place) (`-d` 3.23 to 0.78 times CPython, `abs(d)` 2.46
    to 0.97). Set aside on 2026-11-27 after `test_multiprocessing_forkserver`
    timed out beside it; that test times out and fails as often without
    it (8 runs each, two at once).
  - `iter(obj)` of an instance whose class's `__iter__` is a Python
    function joins the same lane, its result checked as `iter()` checks
    it (`iter(d)` 1.81 to 1.39 times CPython).
  - `n <op> obj` of a plain number and an instance whose class defines the
    reflected method (`2 * v` through `__rmul__`, `1 + v` through
    `__radd__`) left compiled code at every run: the binary-operator lane
    took only an instance on the left. A number's own operator answers
    `NotImplemented` for an instance, so the lane now calls the class's
    Python reflected method directly with the operands swapped, a
    `NotImplemented` from it the operator's `TypeError` with the operands
    in written order (`1 + d` 3.20 to 1.18 times CPython).
  - The enum-member check's plain-class test looked only for an unset
    metaclass, but a class statement records `type` itself, so most
    plain classes still asked the verdict. It now accepts either
    (`"%s" % q` 1.50 to 1.41 times CPython).
  - `format(obj)` of a class that keeps `object.__format__` (which is
    `str(obj)`) joins the same lane as `f"{obj}"`: the Python `__str__`
    (or the `__repr__` `object.__str__` calls) called directly, in place
    when a warm pure leaf, its result checked as `__str__`'s (`format(q)`
    1.38 to 0.66 times CPython).
  - An effect leaf (a method that stores attributes, run frameless with
    its stores buffered) that read back an attribute it had just stored
    went through the general attribute read to find the buffered value,
    after the field read's own search of the buffer. The field read now
    answers with the latest buffered store's value itself (`for x in
    It()` over a class whose `__next__` does `self.i += 1`, then reads
    `self.i`, 1.55 to 1.28 times CPython).
  - `template % obj` of a tuple subclass's instance (a namedtuple's
    `__repr__` runs `repr_fmt % self`) took the general formatter, and in
    compiled code it left for the interpreter every time. Its tuple's
    scalar and string items now go to the native formatter, as an exact
    tuple's do (`repr(p)` of a namedtuple 2.37 to 0.95 times CPython,
    `'%r' % p` 1.96 to 0.78). Compiled `hash(obj)` of an instance whose
    class's `__hash__` is a Python function calls it directly, as `len`,
    `repr` and `format` already did, its result settled as `hash()`
    settles it (`hash(fd)` of a frozen dataclass 2.04 to 1.21).
  - Asking which leaf builtin a callback is (`map(abs, xs)` asks once an
    item) answered builtins from the interpreter's own table with a hash
    lookup every time, since only the registry's answers refreshed the
    one-entry cache in front of it. Those answers refresh it too now, and
    the cache's check is in line in its callers with the lookups out of
    line (`sum(map(abs, xs))` 1.96 to 1.85 times CPython).
  - A frameless leaf evaluation ran `str + str` but declined `str % args`
    and `str * n`, so a `__str__` or `__repr__` that formats its fields
    (`return "Q%d" % self.n`) declined every call until 64 misses revoked
    its verdict for good, and every caller outside the frame JIT's own
    lanes (`"%s" % q`, `"{}".format(q)`, `map(str, xs)`, tier 2's calls)
    paid a full Python call for it. The evaluation now runs both as the
    core loop's string arms do (`"%s" % q` 1.85 to 1.15 times CPython,
    `"{}".format(q)` 1.78 to 1.22, `", ".join(map(str, qs))` 2.00 to
    1.23).
  - An f-string (`FORMAT_VALUE` and `BUILD_STRING`) made a function no
    pure leaf, so a `__str__` or `__repr__` written as `return
    f"P({self.x}, {self.y})"` never evaluated frameless. A plain
    conversion of a string, int, float, bool or `None` (any other piece
    declines) and the join now run in leaf evaluations (`"%s" % p`
    of such a class 1.42 to 1.09 times CPython, `", ".join(map(str,
    ps))` 1.68 to 1.21, `f"{p}"` 0.73).
  - That join first concatenated two pieces and appended the rest one at a
    time, each append regrowing the string. It now joins all of an
    f-string's pieces (up to 16) at once from their registers
    (`f"{type(self).__name__}(x={self.x})"` as a `__repr__` 1.37 to 1.16
    times CPython, `self.__class__.__name__` 1.29 to 1.11).
  - Once `collections` registered `ChainMap`'s native `__contains__`,
    every `x in obj` of an instance asked whether the class was a
    `ChainMap` first, looking `__contains__` up by name, uncached, before
    the class's cached Python `__contains__`. The cached method comes
    first now, and only a class without one asks (`3 in box` of a class
    with a Python `__contains__` 1.37 to 1.18 times CPython).
  - Among the standard library's small loop-free functions, an f-string's
    `!r` (`CONVERT_VALUE`) and `a, b = pair` (`UNPACK_SEQUENCE`) were
    the second and third commonest single instructions keeping one from
    being a leaf. Leaf evaluations now run `!s` and `!r` of strings,
    numbers, bools and `None`, and unpack an exact tuple or list of up to
    eight items (`sorted(pairs, key=f)` with `a, b = pair` in `f` 2.63 to
    1.34 times CPython, `list(map(repr, objs))` with an `!r` `__repr__`
    1.28 to 0.98). A compiled `repr(obj)` of such a class now evaluates
    it in place rather than calling its compiled body (0.82 to 0.87).
  - A fresh generator whose start no fast step runs (a call building its
    loop's iterator, `for i in range(n)`) went through every check of the
    native step, then the fast step's, before declining to the lazy
    resume that runs its first step. Its prologue verdict is now checked
    first (`for x in gen(1)` 1.87 to 1.76 times CPython, about 220
    instructions a generator).
  - Leaf evaluations also run `seq[a:b]` with computed bounds
    (`BINARY_SLICE`, lowered to the slice and subscript they already ran)
    and dict literals of up to eight pairs whose keys a native probe
    hashes and compares (`return {"x": x, "y": y}`; a duplicate keeps the
    first key and the last value, as a literal does): `s[a:b]` in a small
    function 0.81 to 0.67 times CPython, `list(map(lambda w: {"w": w},
    words))` 2.35 to 1.64.
  - So do list literals and tuples past three items (up to eight each,
    built from their own registers): `return [a, b]` 1.05 to 0.87 times
    CPython, `sorted(words, key=lambda w: [len(w), w])` 1.66 to 1.44,
    `list(map(lambda w: (w, w, w, w), words))` 2.67 to 1.80.
  - Two trims to those evaluations: a list or tuple's items are gathered
    in a plain loop (collecting them through `Option` cost 35
    instructions an item), and an f-string's `!r` piece skips the plain
    conversion after it, which only passed the string on
    (`list(map(repr, objs))` with an `!r` `__repr__` 1.06 to 0.96 times
    CPython; compiled `repr(obj)` of one 0.89 to 0.84, against 0.83
    before such a `__repr__` evaluated in place).
  - A builtin type's method called through the type (`map(str.upper,
    words)`, `str.lower(s)`) checked its receiver against the type, then
    cloned the receiver to unwrap a subclass's payload, even for an exact
    value of the type. An exact value now goes straight to the body
    (`list(map(str.upper, words))` 1.91 to 1.55 times CPython).
  - An instance used as an index (`xs[obj]`, `range(obj)`) had its
    `__index__` looked up as an instance attribute, uncached, then called
    as a bound method, and compiled `xs[obj]` left for the interpreter
    every time. A plain instance's class's Python `__index__` is now
    found through the class's cache and evaluated in place when a pure
    leaf, and compiled code reads a list's, tuple's or string's item
    with it (`xs[obj]` 4.77 to 0.87 times CPython, `range(obj)` 4.00 to
    2.75).
  - A binary operator run outside compiled code (`sum()`,
    `functools.reduce`, `operator.add`) called one Python method directly
    only for two instances of one class with no reflected method; anything
    else looked both methods up by name and called them as bound methods.
    It now finds the method as compiled code does: two instances of one
    class (whose reflected method CPython never tries), an instance over a
    scalar, or a number over an instance's reflected method, through the
    class's cache (`sum(objs, 0)` over a class with `__add__` and
    `__radd__` 2.51 to 1.97 times CPython). Bringing that path in line
    showed the compiled one wrong for a built-in subclass's instance over
    a scalar (`Evil(int) + 1` whose `__add__` returns `NotImplemented`):
    it raised the operator's TypeError where the scalar's own slot adds
    the payload. Neither takes that shape now.
  - A method that stores into a dict or list (`self._d[k] = v` in a
    `__setitem__`) was no effect leaf: only attribute stores, buffered
    until the return, were. A subscript store now lands at once where
    nothing after it can decline and no attribute store waits, as
    compiled stores run it (a displaced value whose release could run
    code declines, and the one it displaces is held until the evaluation
    ends, since registers may still borrow from inside it, as
    `xml.dom.pulldom`'s `_emit` reads an event out of the node it then
    unlinks); anywhere else the evaluation declines (`d[k] = v`
    through a Python `__setitem__` from a tier-2 loop 2.17 to 1.19 times
    CPython).
  - A pure-leaf callback called without its trailing defaulted
    parameters (`map(scale, xs)` of `def scale(x, factor=2)`, a sort key,
    `c.get(k)` of `def get(self, k, default=None)` through `map`) wasn't
    evaluated in place: the native callers' leaf call wanted every
    parameter given. The function's defaults now fill them, unless
    keyword-only parameters, `**kwargs` or a replaced `__defaults__` are
    in play (`list(map(scale, xs))` 3.89 to 1.26 times CPython,
    `sorted(xs, key=scale)` 4.23 to 1.22).
  - So do the dunder calls the runtime makes itself (`call_dunder_function`:
    operators outside compiled code, tier 2's subscripts), and `round(obj)`
    now finds a plain instance's class's Python `__round__` through the
    class's cache and calls it so, rather than looking it up by name and
    calling it as a bound method (`round(obj)` with `def __round__(self,
    ndigits=None)` 3.95 to 1.40 times CPython).
  - A compiled leaf plan's `isinstance(other, C)` (the first test of most
    `__eq__` methods) went through the builtin call's method-slot and
    kind lookups before the check itself. It now goes straight to the
    check, as the core loop's leaf arm runs it (`x in objs` over a class
    whose `__eq__` tests `isinstance` first 1.63 to 1.42 times CPython).
  - `list()`, `tuple()` or `sorted()` of a range's iterator
    (`reversed(range(n))`, a partly consumed `iter(range(...))`) stepped
    it an item at a time into an unsized vector. The rest of its ints is
    now built at once, presized, the iterator moved to where its steps
    would leave it (`list(reversed(range(20)))` 1.73 to 0.97 times
    CPython).
  - A store through a property's Python setter (`obj.v = x`) first tried
    the plain store, which failed only after checking the class, and
    then looked the property up again through the class's cache before
    running the setter. The store's site now remembers the property and
    its setter under the class's attribute version, so later stores at
    that site skip the plain store and the lookup. A re-initialized
    property, a new `__setattr__` or a receiver of another class takes
    the full path again. A local receiver's store went from 1.39 to 0.92
    times CPython, a global's from 1.43 to 0.90 and a slotted class's
    from 1.49 to 0.92.
  - A read answered by a class's Python `__getattr__` rechecked the whole
    default lookup each time: the class's `__getattribute__`, a cached
    verdict that the class lacks the name, the instance's own dictionary
    and the hook's lookup. A site that saw the hook answer now keeps the
    class version only when the class certainly lacks the name, and under
    that version probes only the instance's dictionary. A compiled leaf
    plan's `d.get(k, default)` also probes the dictionary directly
    instead of going through the builtin's method slot and kind lookups
    (`def __getattr__(self, name): return self.data.get(name, 0)` 1.35
    to 1.04 times CPython, a hook that returns a constant 0.88 to 0.62).
  - A compiled leaf plan's `len(x)` of a `str`, `list`, `tuple` or `dict`
    went through the builtin's method slot, its kind and the general
    builtin call. It now reads the length in line, as the plan's `hash(x)`
    already did. `min` and `max` with a key compared each pair of keys
    through the full rich comparison; keys that compare without running
    code (numbers, strings, tuples of them) now compare natively first
    (`max(words, key=lambda w: len(w))` 1.42 to 1.21 times CPython,
    `key=lambda w: (len(w), w)` 1.51 to 1.28).
  - A compiled call of `functools.partial(operator.add, 3)` settles its
    site on `operator.add`, the call the core loop makes once it unwraps
    the partial. The site's lane then saw the partial instance, missed,
    and went through `h_call`'s whole chain of lanes before reaching the
    builtin's fast half. The lane now unwraps the partial itself and runs
    that fast half on the stored argument and the call's (1.26 to 0.98
    times CPython).
  - `any()` and `all()` of a `map` or `filter` stepped it through the
    general iterator protocol and tested each item's truth in full. They
    now step a native adapter the way its own native step does, read a
    plain item's truth directly, and settle a `map` builtin's leaf kind
    once rather than per item. ASCII `str.isupper()` and `str.islower()`
    read bytes instead of case tables, `str` methods check their argument
    count in line, and `str.split` with a one-byte separator allocates its
    list once for a short line (`any(map(str.isupper, words))` 2.44 to
    1.73 times CPython, `all(map(str.islower, words))` 2.28 to 1.50,
    `"a,b,c".split(",")` 1.32 to 1.07).
  - A named tuple's field read in compiled code (`p.x`) tried the site's
    field and class memos, which never hold a field descriptor's answer,
    before the tuple field stamp that answers it. The stack, local and
    inlined-body read helpers now check that stamp before their slower
    lanes (`p.x + p.y` of a global 850 to 546 instructions an iteration,
    `self.x` in an inlined method 1,476 to 731, 0.52 times CPython). A method call with a computed argument on an instance whose
    site cached a native method (`od.move_to_end(i % n)`) skips the fused
    call's general native path for the method load and the call site's
    native lane, and `OrderedDict` leaves borrow its two dicts instead of
    cloning them (1.74 to 1.28 times CPython).
  - `sorted(xs, key=attrgetter("name"))` read each key through the
    getter's general attribute read. The sort now settles the getter's
    name once and, for a `__slots__` class, the slot's position once per
    class (2.67 to 0.96 times CPython). `list(filter(f, xs))` with a leaf
    builtin predicate runs it in place, as `map` does, then tests the
    result's full truth, and `str.isalpha`, `isalnum`, `isspace`,
    `isdigit`, `isdecimal` and `isnumeric` read ASCII text in one pass
    (`list(filter(str.isalpha, words))` 2.08 to 1.52).
  - A boolean comparison from native code (`min`, `max`, `in`,
    `list.index`) of a plain instance whose comparison method is a pure
    leaf now evaluates that method in place, forward or reflected, ahead
    of the protocol's lookups and call layers. A `!=` that `object.__ne__`
    answers (a class defining only `__eq__`) inverts the leaf `__eq__`'s
    answer the same way, in compiled code too (`a != b` 3.13 to 0.60
    times CPython, `min(objs)` 1.71 to 1.24, `objs.index(x)` 1.76 to
    1.39, `max` of a `total_ordering` class 2.88 to 1.95).
  - A comparison of two instances inside a pure method (`self != other`
    in `total_ordering`'s `__gt__`, `self.p == other.p` in an `__eq__`)
    declined the whole leaf evaluation, so the method ran as a full call.
    Leaf plans, interpreted and compiled, now run the instances'
    comparison method as a nested leaf call, under the nested-call limit
    and never while a store waits (`max` of a `total_ordering` class
    1.95 to 1.18 times CPython).
  - `del buf[i]` of a bytearray left compiled code for the interpreter
    on every call. The container instruction lane now removes the byte in
    place when no buffer view holds the bytearray. `str.splitlines()` on
    ASCII text skips the runs between line breaks a word at a time, and a
    line with no break gives the string itself, as CPython does
    (`ba.extend(b"x"); del ba[-1]` 1.99 to 0.96 times CPython,
    `s.splitlines()` of one line 1.25 to 0.82).
  - A sort key that is a lambda returning one part of its argument
    (`lambda kv: kv[1]`, `lambda r: r["age"]`, `lambda p: p.x`) ran as a
    leaf call for every item. The sort now reads such a lambda's shape
    once and takes each item's part directly, as it does for
    `itemgetter` and `attrgetter`, unless a trace or profile hook is
    active (`sorted(d.items(), key=lambda kv: kv[1])` 1.39 to 0.62
    times CPython).
  - `f(*args)` in compiled code of a warm leaf function reached the leaf
    through three layers built for a frame view of the call. A lane ahead
    of them now evaluates a leaf whose parameters the tuple fills exactly
    in place, releasing the operands last first when the tuple held the
    last references to its items, as the full call does (`f(*args)` 1.39
    to 1.09 times CPython). Leaf plans read `len()` of a list or dict
    without a borrow guard, and the check that a builtin's fast half only
    reads its arguments is one set lookup instead of scanning three
    tables.
  - Tier 2 reads the count of weak references made before and after
    every native method call (`d.append(x)` on a deque), to leave for the
    interpreter when the call made one. The count was a thread-local,
    which costs a runtime call on macOS; it is now one process-wide atomic
    read with a plain load (`d.rotate(1)` in a loop 1.28 to 1.12 times
    CPython).
  - The one-part lambda shape the sort reads (`lambda w: w[0]`) is now
    decided once per code object and read by every native adapter's
    callback (`map`, `filter`, `itertools.groupby`, `min`/`max` keys),
    strings' items included, rather than run as a leaf call per item
    (`groupby(words, key=lambda w: w[0])` with `list(g)` 1.56 to 1.43
    times CPython).
  - A `for` loop over an `itertools` adapter stepped it through four
    dispatch layers, each testing for the kinds it takes (a `chain` cost
    about 200 instructions an item before reading it). `islice`, `chain`,
    `count` and `cycle` now step in one small helper ahead of them, an
    `islice`'s skipped items included (a step other than 1 used to take
    the general path every time), and every other adapter goes straight
    to its own step. A two-source `zip_longest`, `zip(count(), xs)` and
    `compress` over lists read their cursors in place, and `next()` and
    `sum()` use the same steps. Against CPython: `for x in islice(ys, 5,
    95)` 2.49 to 1.28 times, `for x in chain(ys, ys)` 1.78 to 1.18, `for
    x, y in zip_longest(ys, ys)` 5.07 to 1.15, `for i, y in zip(count(),
    ys)` 2.47 to 1.16, `for x in compress(ys, sel)` 2.20 to 1.42,
    `list(zip_longest(ys, ys))` 2.47 to 1.16 and `sum(islice(count(),
    100))` 3.74 to 2.18.
  - `heapq` compared tuple entries (`(priority, count, task)`, the usual
    heap item) through the full comparison protocol, about 440
    instructions a comparison. Two exact tuples that differ first at a
    pair of ints, floats or strs (or are equal throughout such pairs)
    now compare in place, as two scalars already did; anything else,
    NaNs included, still takes the full comparison (`heappush` and
    `heappop` of `(int, int)` entries 1.39 to 0.73 times CPython, a
    Dijkstra loop over a dict graph 1.14 to 0.67).
  - Tier 2 keeps each object a loop reads off another in a table entry
    until the activation leaves, so a loop that walks a linked structure
    (`while n is not None: t += n.v; n = n.nxt`) added an entry a node
    through the read's helper: 486 instructions a node against the frame
    JIT's 185. Tier 2 now leaves a function whose loops do that
    (`x = x.attr` of the object lane) to the frame JIT unless they do
    enough typed arithmetic or make a typed Python call, as it already
    did for loops over lists of objects (the walk above 1.71 to 0.65
    times CPython with slotted nodes, 1.49 to 0.63 with dict-backed
    ones).
  - `itertools.accumulate(xs, func)` called its function through the
    full call machinery for every item. Over a list or tuple, a callback
    that runs no Python frame (`operator.add`, `max`, a small lambda)
    now runs in place while the running value is a plain scalar, as
    `map`'s callback does (`list(accumulate(xs, operator.add))` 3.18 to
    1.57 times CPython).
  - A deque is a Python class over native helpers, and several of its
    protocols still ran Python or left compiled code. `for x in d` now
    gets its iterator, steps it and ends without leaving compiled code
    (the loop's end used to raise `StopIteration` twice and resume in
    the interpreter); `list(d)`, `sorted(d)` and the like copy the items
    off the backing list; `x in d` searches plain items natively;
    `deque(range(n))`, `deque("text")` and `deque(xs, maxlen)` (so
    `d.copy()`) build the instance directly; and `extend` steps any
    iterable in a native loop. Each lane checks, once per class version,
    that the class still has the native method. Against CPython: `for x
    in d` 8.01 to 2.37 times, `list(d)` 3.90 to 0.99, `5 in d` 2.65 to
    0.80, `deque(range(10))` 2.37 to 0.71, `d.copy()` 1.87 to 1.06 and
    `d.extend(range(3))` with three `popleft` calls 3.58 to 2.32.
  - A subscript of a dict subclass (`defaultdict`, `Counter`, a plain
    subclass) took its in-place lane only for a `str` or `int` key that
    something else also held: a tuple key, or a key the subscript held
    alone (`d[w + "x"]`), fell to the method lookup, and a `defaultdict`
    miss with such a key left compiled code. Reads and stores now go to
    the payload as an exact dict's do, for any key that compares
    natively, a missing `defaultdict` key built in place, in the frame
    JIT (the site that once ran `__missing__` included) and in tier 2.
    Against CPython: `g[w + "x"].append(w)` on a fresh `defaultdict`
    3.41 to 1.09 times, `g[(j, j)].append(j)` 3.57 to 1.14, `dd[(a, b)]`
    1.40 to 0.87, `dd[(a, b)] += 1` 1.77 to 0.97, and grouping words by
    `"".join(sorted(w))` 1.45 to 1.02.
  - Several operations on dict subclasses went through the mapping
    protocol a key at a time where an exact dict takes one native pass.
    A `for` loop over a `defaultdict` or `Counter` left compiled code to
    find `__iter__`; it now gets the payload's iterator in place, and
    `list(d)`, `sorted(d)` and the like collect the payload's keys.
    Merging or copying from a subclass that keeps dict's `__iter__`,
    `keys` and `__getitem__` (remembered per class version) reads its
    table directly, as CPython's `dict_merge` does: `Counter(c)`,
    `c.copy()`, `d.update(c)`, and `defaultdict(f, d)` (so `dd.copy()`)
    copy the table whole. An exact `OrderedDict` hands its entries over
    in its own order for `dict(od)` and `od.copy()`. `dict == dict`
    compares in place while keys and values settle natively, instead of
    copying both dicts first, and `key=d.get` of such a subclass runs in
    place. Against CPython: `od.copy()` 11.61 to 2.23 times,
    `Counter(c)` and `c.copy()` 6.74 to 0.92 and 1.03, `dd.copy()` 4.06
    to 1.00, `list(dd)` 3.86 to 0.96, `dict(od)` 3.62 to 0.83, `max(d,
    key=d.get)` 3.83 to 1.74, `dd == od` with tuple keys 3.56 to 2.67,
    and `for k in dd` 2.38 to 1.57 (what is left there is every dict's
    iteration step, 1.3 to 1.5 times CPython's).
  - An `OrderedDict` store by a tuple key, or by a key the store held
    alone, left compiled code: its in-place store took `str` and `int`
    keys only, and settled an owned key's release before storing. It now
    takes any key the store's leaf half probes natively and releases an
    owned key in full afterward. `od.copy()` and `OrderedDict(od)` of a
    dict whose order is its payload's own (nothing moved to an end, keys
    that compare natively) copy both tables whole instead of storing a
    key at a time. Against CPython: `od.copy()` 2.23 to 0.52 times,
    `OrderedDict(od)` 1.31 to 0.61, and filling an `OrderedDict` by
    tuple keys then draining it with `popitem` 2.83 to 1.47.
  - `==` between instances of list, tuple, set or dict subclasses that
    inherit their type's equality (two named tuples, a named tuple and a
    tuple) left compiled code and compared an element at a time through
    the interpreter; such operands now compare as their payloads, as a
    number or string subclass's already did. A `for` loop over a set
    subclass took a general step in the interpreter for every element;
    it and `list()` of one now use the payload's iterator. `sum()` of an
    `array.array`, a deque or such a subclass sums the items in one pass
    while they are plain numbers. Against CPython: `L(xs) == L(ys)`
    10.86 to 1.29 times, `T(xs) == T(ys)` 7.21 to 1.33, `S(a) == S(b)`
    4.59 to 0.74, `for x in S(a)` 10.03 to 1.10, and `sum(array)` 11.17
    to 1.54.
  - The compiler's memo of nested functions' free names (kept by each
    function's place in the tree) also answered for the copies of
    statements the compiler makes and frees along the way (a class
    body's, for name mangling): a later copy could land where an earlier
    one had been and get its answer, so a module could end up holding
    `__class__` as a free name with no cell behind it ("bad cell index"
    importing `test_dataclasses`, depending on where allocations fell).
    The memo now keeps only the functions of the tree the compilation
    was given, which lives unchanged until it ends.
  - A named tuple (or any tuple subclass that inherits `__hash__` and
    `__eq__`) used as a dict key or set element was hashed and compared
    through the general path on every probe; its payload now hashes and
    compares natively. A truth test alternating between two or three
    classes thrashed the single remembered verdict; three more are kept.
    A slice of a `range` with machine-sized bounds no longer goes through
    big-integer arithmetic, and `len()` of a mapping proxy or memoryview
    is read in compiled code. Against CPython: `d[nt]` 8.74 to 1.61
    times, `hash(nt)` 2.94 to 1.06, `nt in s` 6.46 to 3.44, truth tests
    of two and three classes in one loop 3.65 to 1.05 and 3.88 to 1.21,
    `r[2:8]` 4.28 to 1.68, `len(mappingproxy)` 4.15 to 1.21, and
    `len(memoryview)` 4.45 to 1.58.
  - A `for` loop over an `array.array` called the iterator's `__next__`
    through the general step for every item; the loop now builds the
    iterator with no Python code and reads each item off the buffer in
    its own small helper, and `tolist()` reads them in one pass.
    `hasattr()` and `getattr()` with a default on a `SimpleNamespace`
    answered a miss by building and discarding an `AttributeError`; they
    now answer from its dictionary. A store to a namespace that isn't a
    local (`cfg.x = v` on a global) left compiled code on every pass.
    `+` and `*` on list and tuple subclasses that keep their base's
    methods run as their payloads' operations, a set subclass built from
    a set copies its table whole, and the default reduction of an
    instance with `__slots__` (what `copy.copy()` and `pickle` ask for)
    is built natively once `copyreg` has left the slot names on the
    class. Against CPython: `for x in array` 7.96 to 2.05 times (floats
    5.44 to 1.45), `array.tolist()` 4.63 to 1.67, `hasattr(ns, "z")`
    7.56 to 1.04, `ns.b = i` on a global 2.52 to 0.95, `L(xs) + L(ys)`
    3.83 to 2.48, `S(s)` 3.15 to 1.58, `x.__reduce_ex__(4)` of a slotted
    instance 11.75 to 1.45, and `copy.copy()` of one 4.61 to 1.50.
  - `datetime.time` had no native lanes: building one ran the Python
    `__new__` and its checks (16,000 instructions), and hashing,
    comparing or formatting one ran Python methods. An exact `time` is
    now built, read, hashed, compared and formatted natively, as `date`
    and `datetime` are, and so are `datetime.time()`, `timetz()`,
    `combine()`, `date.fromordinal()` and `str()` of a date or datetime.
    `hash()` of a date, time, datetime or timedelta, and a dict or set
    probe by one, reach the native hash without a call, and a field of a
    value that isn't a local (`CONFIG_DATE.year`) is read ahead of the
    site's other lanes. `setattr(obj, name, value)` stores into a
    `__slots__` member in place. Against CPython: `time(1, 2, 3)` 9.39
    to 1.07 times, `dt.time()` 33.95 to 2.67, `hash(t); t == t` 10.53 to
    3.16, `t.isoformat()` 2.48 to 0.44, `datetime.combine(d, t)` 2.94 to
    1.17, `date.fromordinal(n)` 5.33 to 0.86, `str(dt)` 4.00 to 0.51,
    `hash(dt)` 3.91 to 1.35, `GLOBAL_DATE.year` 1.70 to 0.67, and
    `copy.copy()` of a slotted instance 1.50 to 1.34.
  - A `for` loop over an `OrderedDict`, or over its `keys()`, `values()`
    or `items()` view, left compiled code at `GET_ITER` to call the
    native `__iter__` through the interpreter and registered the iterator
    with the collector; the loop now builds the order iterator in place,
    unregistered like a plain dict's. `array.array`'s `pop`, `insert`,
    `remove`, `extend`, `reverse`, `count`, `index`, `tobytes`, `in`,
    `del` and `==` were Python methods over a list copy of the array;
    they have native halves that read the buffer (for subclasses too, as
    CPython's C methods do), and a tuple builds an array natively. A
    multi-name `operator.attrgetter` reads plain attributes without a
    frame. Tier 2's pin memo keeps each tag beside its pin index, a
    set's entries together, so a lookup reads one stretch of memory.
    Against CPython: `for k in od` 3.97 to 1.66 times, `for k, v in
    od.items()` 3.07 to 1.82, `attrgetter("x", "y")(p)` 3.66 to 1.79,
    `a.append(x); a.pop()` 6.62 to 0.98, `a.insert(0, x); a.remove(x)`
    12.19 to 1.24, `a.index(x); a.count(x)` 1.39 to 0.45, and
    `array("i", (1, 2, 3))` 4.23 to 1.01.
  - Tier 2 aborted the process ("below the cap") when one of its
    attribute reads returned an instance whose class defines `__del__`:
    a pin never holds such a value (it would delay the finalizer), and
    the read took a refused pin for a full table. The read now hands the
    value back to the interpreter, as it does at the cap. A hot loop
    reading such an attribute (`x = self.resource`) crashed on `main`
    too.
  - A store to a module attribute from outside the module (`mod.x = v`,
    as `warnings.catch_warnings` rebinds `warnings.filters`) went through
    the dict's general insert, which re-stamps it: every cached global
    load in that module then missed and left compiled code once. A name
    the module already holds is now rebound in place, as `STORE_GLOBAL`
    rebinds it (the builtins module keeps the stamping store, which the
    sites that fuse `len(x)` rely on), and the store has a lane in
    compiled code. Native functions run in place from compiled code only
    when listed as never reading the calling frame; `sys.getsizeof`,
    `abc`'s instance and subclass checks, `time.mktime`, the `datetime`
    and `warnings` helpers, `open` and the `os` file calls, `pickle` and
    `json` round trips, `binascii`, `csv` and `re`'s cache were missing
    and left compiled code on every call. Truth tests of a class, mapping
    proxy, range, slice, memoryview, complex, property or dict view on
    the stack (`x = cls or default`), `n in range(...)`, a range's
    slice and `del buf[a:b]` of a bytearray also left it. Against
    CPython: `with warnings.catch_warnings()` 3.48 to 1.70 times,
    `isinstance(x, Proto)` for a runtime-checkable protocol 4.08 to 2.67,
    `sys.getsizeof(x)` 2.43 to 0.68, `d.isocalendar()` 14.61 to 6.42,
    `27 in r` 1.39 to 0.33, `r[2:8]` 1.66 to 0.68, and `buf.extend(b);
    del buf[-2:]` 1.86 to 1.01.
  - A call to a small function that takes `**kwargs` (`def f(a, **kw)`)
    fell between two lanes in compiled code: the frameless leaf lane
    turns away a body with extended parameters, and the direct call
    turned away every leaf, expecting the leaf lane to take it. Such a
    callee now takes the direct call. `+` and `*` on a `list` or `tuple`
    subclass that overrides neither reached the payload's concatenation
    only after the compiled operator had left for the interpreter; the
    operator's helper now answers from the payloads itself. A
    `datetime.time`'s native hash, comparison and accessors looked each
    field up by name; they now read the slots by position, as the date
    and datetime natives do. Against CPython: `f(i)` for
    `def f(a, **kw)` 2.14 to 1.26 times, a method of that shape 2.12 to
    1.33, `sub + sub` for a list subclass 2.15 to 1.42 and for a tuple
    subclass 2.20 to 1.11, `sub * 2` 2.16 to 0.99, `hash(t); t == t` for
    a `time` 3.09 to 1.72, and `datetime.combine(d, t)` 1.22 to 1.00.
  - A generator resumed from compiled code (`for v in gen():`,
    `next(g)`) repeated, on every resume, checks that depend only on its
    code and the pc it rests at: that no `yield from` rests there, that
    the native code enters there, the body's verdict, the stack room.
    The native code now remembers each pc a suspended generator has
    resumed at and come to a `yield` or `return`, and a resume there asks
    only what can change between two resumes (the frame's own extra
    state, the recorder, the recursion depth, a body that lately stopped
    partway): 296 to 219 instructions a resume before the body runs. A
    slice with a `slice` object key (`xs[::2]`) went through the
    subscript helper's general lanes before the slice lane, and a list's
    contiguous slice copied item by item; `GET_ITER` of a list or tuple
    tested the other kinds first; and the frame JIT stepped a tuple's
    iterator through a helper call an item. A tuple loop now steps in
    line, as a list's does. Against CPython: `for v in gen(10)` 2.11 to
    1.90 times, four `next(g)` calls 1.11 to 0.98, a generator method
    loop 2.27 to 2.02, `zip(gen(), gen())` 2.23 to 2.09,
    `xs[:]; xs[::2]; xs[-3:]; xs[2:8]` 1.37 to 1.23, a nested
    comprehension over tuples of rows 1.44 to 1.28, and
    `for x in tup: pass` with tier 2 off 1.52 to 1.05. A recursive
    `yield from` walk pays the new check without using it (3.02 to
    3.08); generator loops remain about twice CPython's cost.
  - `xml.etree.ElementTree`'s natives (WeavePy has no `_elementtree`
    accelerator; the Python `Element` has native bodies) were reached the
    slow way from compiled code. `for child in elem` left it at
    `GET_ITER` on every loop and again at the loop's end, where the
    native iterator's last step raised a `StopIteration` for the
    interpreter to catch; `elem.find(path)`, `findall` and `findtext`
    rebuilt the path's steps from `ElementPath`'s cache on every call
    (four dictionary lookups by name, a tuple built to hash, each select
    closure decoded again); and the iterator read `_children` and `tag`
    by name through the instance dictionary. `GET_ITER` and `FOR_ITER`
    now have lanes for an element and its iterators (`iter()` and
    `itertext()` too), which end without an exception; each module keeps
    the steps of the last four paths, valid while nothing has stored
    into `ElementTree`'s namespace, `ElementPath`'s, or its cache; and
    fields are read by position where the instance's values lie over the
    class's shared names. Against CPython's C accelerator:
    `for child in elem` 4.57 to 2.19 times, `elem.find("name")` 4.5 to
    2.2, `findtext` 4.9 to 2.1, `findall("item")` 1.75 to 1.09,
    `for e in root.iter("item")` 3.17 to 2.56, a full `iter()` walk 7.40
    to 5.90, and a loop that reads an attribute and a child's text of
    each item 3.25 to 2.20. The generator resume's new check moved to
    the code object (four resume pcs in one word), so a generator
    resting in a `yield from` is turned away before its locals are
    looked at: the recursive walk is back at 3.03.
  - An aware `datetime` whose `tzinfo` is a `zoneinfo.ZoneInfo` ran
    almost everything as Python code. The `datetime` natives took only
    `None` or an exact `timezone` for a `tzinfo`, so building such a
    value, `replace(tzinfo=zone)`, and every operation on it fell back
    to `_pydatetime`; each offset it then asked its zone for was
    `ZoneInfo`'s pure-Python lookup (CPython has `_zoneinfo` in C): the
    local timestamp, a bisection of the transitions and, past the last
    one, the POSIX rule's two transition days of the year; and the
    fields of a value the Python `__new__` had built were read by name,
    a string scan each. The natives now keep any `tzinfo` object (an
    instance of a `tzinfo` subclass, as the constructor checks), read
    such a value's slots by position, and ask a new native lookup
    (`stdlib::zoneinfo_native`) for a zone's offset, which reads the
    zone's own data in place on every call, so it agrees with the Python
    methods whatever is done to the zone. It serves a class that
    resolves the zone methods to the base class's own and an instance
    whose dictionary holds only what the module sets; anything else runs
    the Python code. The zone's own `utcoffset`, `dst`, `tzname` and
    `fromutc` have native bodies over the same lookup. Against CPython,
    for a `ZoneInfo("America/New_York")` value: `dt.utcoffset()` 8.42 to
    0.86 times, `dt.replace(tzinfo=zone)` 16.86 to 1.85, building one
    3.64 to 0.36, `utc_dt.astimezone(zone)` 11.49 to 0.95,
    `datetime.now(zone)` 15.60 to 1.13, `fromtimestamp(t, zone)` 10.15 to
    0.84, `dt.isoformat()` 6.18 to 0.28, `dt.timestamp()` 9.16 to 0.30,
    `a < b; a - b` 8.84 to 1.94, `hash(a); a == b; a - b` across zones
    20.02 to 0.77, and `zone.utcoffset(dt)` 9.07 to 2.79.
  - `codecs.lookup(name)` normalised the name in Python code (a loop
    over its characters) up to three times a call before reaching its
    cache; it now remembers the codec each spelling last resolved to
    (the registry's own object, emptied with the registry's cache), so a
    repeated lookup is one dictionary probe. A pass that printed every
    native function the in-place lane refused across the stdlib sweeps
    and the everyday battery found nineteen more that never read the
    calling frame and left compiled code on every call:
    `string.Formatter`'s two parsers, `contextvars.copy_context`, the
    `datetime` class methods, `os.path`'s `normpath` and `splitroot`
    helpers, `re`'s cached compile and match entry, `os.walk`,
    `time.strptime`, the tokenizer, the XML parser's constructor and
    `ElementTree`'s serializer, and the event loop's per-run
    bookkeeping. Against CPython: `codecs.lookup("utf-8")` 9.84 to 0.72
    times, `string.Formatter().format(...)` 2.37 to 1.32, and
    `contextvars.copy_context()` 6.17 to 2.41.
  - `datetime`, `date`, `time`, `timedelta` and `Decimal` values were
    fast under compiled code's own operators and slow under everything
    else. A builtin that compares, adds, hashes or tests them (`sorted`,
    `max`, `min`, `sum`, `bisect`, `heapq`, `in`, `list.index`, a tuple's
    comparison, a dict's keys, `bool`, `abs`, the `operator` functions)
    went through the general dunder protocol to reach the native method:
    about 1,900 instructions a comparison, in the method lookups, a bound
    method and the call. The general comparison, binary operation and
    key equality now try the native comparison and arithmetic first for
    a natively served left operand, as `COMPARE_OP` and `BINARY_OP` do;
    truth takes a native `__bool__`'s pure half (only opaque natives
    were admitted, so `if delta:` and `if amount:` took the full path);
    unary minus and plus, `abs`, `round`, `int` and `float` call a native
    dunder's body directly, in compiled code too; a `Decimal` hashes and
    compares as a dict or set key without leaving compiled code, and a
    dict display takes these values as keys; and a `Decimal` compares
    with an `int` or a `float` natively (the float by its exact value,
    `FloatOperation` recorded or raised as the context says). Against
    CPython: `sorted(datetimes)` 12.98 to 2.68 times, `max(dts);
    min(dts)` 9.47 to 2.67, `sum(timedeltas, timedelta())` 6.21 to 2.42,
    `sorted(dates)` 12.46 to 2.86, sorting `(datetime, int)` tuples 12.23
    to 3.05, `bisect`, `in` and `index` over datetimes 11.18 to 3.41, a
    heap of datetimes 5.03 to 2.20, `sorted(decimals); max; min` 5.99 to
    1.67, `sum(decimals)` 3.12 to 1.69, `bool(dec)` 5.63 to 1.49,
    `dec > 5` 2.56 to 0.49, `dec == 1.5` 15.94 to 0.22, `abs(dec); -dec;
    +dec` 3.30 to 2.09, and a `Decimal` as a dict key and set member
    6.05 to 3.27.
  - A dict subclass built from a dict (`MyDict(d)`) copied the dict
    three times: `dict.__init__` asked for the mapping as a new dict,
    cloned each of its entries into a vector, and inserted them one by
    one. An exact dict's table is now copied whole into an empty target,
    as `dict(d)` copies it. Five more native functions that never read
    the calling frame run in place from compiled code:
    `decimal.getcontext` (which every `Decimal` method without a native
    body calls), `dict.fromkeys`, `hmac.compare_digest`,
    `zlib.decompressobj` and `json`'s scanner constructor. A decimal
    context's flag mapping copied itself with `dict(self)`, which read
    each entry through its own checked `__getitem__`; it copies its
    entries directly. Against CPython: `MyDict(d)` 4.93 to 2.56 times,
    `decimal.getcontext()` 6.05 to 1.57, `ctx.flags.copy()` 24.00 to
    1.47, `decimal.Context(prec=10)` 40.85 to 24.14, `ctx.copy()` 18.97
    to 16.37, `with decimal.localcontext(): pass` 11.19 to 9.27, and
    `json.loads(..., object_hook=f)` with a custom encoder's `dumps`
    1.46 to 1.23. The context objects themselves remain Python code.
  - An instance of a `str`, `bytes`, `int`, `float`, list or tuple
    subclass that keeps its base's methods (a named tuple, an `IntEnum`
    or `StrEnum` member, a plain `class Name(str)`) reached every
    builtin through the generic method protocol: a comparison looked up
    `__lt__` on the class, built a bound method and called it, about
    2,000 instructions where the payloads' own comparison takes a few
    dozen. Comparisons, binary and unary operators, `int()` and
    `float()`, hashing and equality as a dict key or set member now
    work on the payloads directly when the class keeps the base's
    methods for the operation (a verdict remembered per class version),
    and an immutable payload's hash is remembered on the instance. A
    subclass's instance on the right of a comparison still has its
    reflected method run first, so the items of `[a] == L([b])` compare
    `b` against `a` as CPython's do, and a subclass made unhashable
    stays unhashable. Against CPython: `sorted(names); max(names);
    min(names)` over a `str` subclass 11.51 to 2.03 times,
    the same over an `int` subclass 11.55 to 3.87, a `float` subclass
    12.86 to 3.90, an `IntEnum` 12.39 to 3.98 and a `StrEnum` 12.42 to
    2.14; `sorted(named_tuples)` 6.95 to 1.59, `max` and `min` of them
    6.23 to 1.78, `set(named_tuples)` 3.25 to 2.19, a tuple subclass's
    sort and set 6.26 to 1.73; sets and dict comprehensions keyed by
    such values 4.72 to 3.05; `bool`, `abs`, negation, `int()`,
    `float()`, `str()` and `len()` of them 3.15 to 1.75; `+`, `*` and
    `/` on them 2.07 to 1.23; and `int(dec); float(dec); round(dec)` of
    a `Decimal` 2.63 to 1.87.
  - Each step of an `async for` over an async generator built an
    `asend` awaitable, drove it through the interpreter's `SEND`,
    raised a `StopIteration` to carry the item back and caught it, and
    a loop holding one was never compiled, because its step, its start
    and its end all left compiled code. The step now resumes the
    generator in place, in the interpreter and in compiled loops alike:
    the item goes straight to the loop's target, and only a suspension
    on an inner `await` makes the awaitable (already driven) for the
    consumer to yield through. `GET_AITER` and `END_ASYNC_FOR` run in
    compiled code, a class's coroutine `__anext__` is awaited as a
    direct call is (no bound method or coroutine object unless
    something needs one), and an `await` of an `asend`, `athrow` or
    `aclose` awaitable (`await anext(g)`) is driven from compiled code
    without the `StopIteration`. Against CPython, under `asyncio`:
    `async for v in agen(10)` 3.62 to 1.49 times, the same with work in
    the body 3.31 to 1.39, over a generator that awaits per item 2.80
    to 1.37, over a generator wrapping a generator 3.71 to 1.57, over a
    class with `__aiter__` and `__anext__` 3.12 to 1.16, an async list
    comprehension 3.53 to 1.86, one with a condition 3.50 to 1.41, an
    async dict comprehension 2.71 to 1.35, `await anext(g)` 3.18 to
    1.15, and an awaiting consumer of an awaiting generator 2.77 to
    1.21. Driven by hand, with no event loop, the ten-item loop went
    from 3.34 to 0.92. What remains under `asyncio` is per generator,
    not per item: the event loop's first-iteration hook and the weak
    set it keeps the generator in, and `await g.asend(v); await
    g.aclose()` (4.43 to 3.42).
  - Weak reference callbacks ran with the interpreter's "pending
    finalizers" gate still raised: the finalizer drain, which runs
    first, re-raised it for the callbacks still queued, and the
    callback drain never lowered it, so every callback and everything
    it called took the slow call paths (a full frame, no lean
    activation, tier 2's general entry). The callback drain now lowers
    the gate as the finalizer drain does. The weak tables' own
    bookkeeping also runs natively: `WeakSet.add` and
    `WeakKeyDictionary.__setitem__` of a new item that hashes by
    identity make the reference and insert it without their Python
    methods' frames, and the tables' three removal closures (the
    callbacks those references carry) have native twins that the
    callback drain runs in their place when the closure is the
    table's own and the table is of the class it was written for.
    Against CPython: a `WeakSet` add and the item's death 4.60 to 1.81
    times, a `WeakKeyDictionary` store and the key's death 5.10 to
    2.37, a `WeakValueDictionary` store and the value's death 1.98 to
    1.26, a reference with a Python callback 3.44 to 2.22, and, since
    `asyncio` keeps every running async generator in a weak set, an
    empty `async for` over a fresh generator 3.64 to 2.61, the ten-item
    loop 1.57 to 1.34, a generator wrapping a generator 1.57 to 1.31
    and an async comprehension with a condition 1.41 to 0.98.
  - A class attribute store advanced the class's attribute version even
    when it changed nothing, and every cache keyed on that version (the
    MRO lookup cache, each site's resolution, the construction plan)
    started over. Three changes narrow that. Storing the very object a
    name already holds is no change at all (`weakref.finalize` sets
    `finalize._dirty = True` per instance, which emptied the class's
    caches each time). The MRO lookup cache, which records where a name
    resolves and reads the value again at each hit, is keyed by a
    "shape" version that a store replacing an existing entry's value
    leaves alone. And a store that replaces one plain data value with
    another (`Counter.count += 1`) carries the class's construction
    plan, which reads only `__new__`, `__init__` and
    `__abstractmethods__`, across the version change. Tier 2 also
    claimed the calls of any `__init__` that names its own class
    (`self.v = v + C.base`): the class's constructor entry made the
    function look self-recursive, the claim kept it off the lean call
    path and the frame JIT's direct constructor call, and tier 2's own
    form of it is one the interpreter never enters, so each
    construction ran through the fully framed path. The claim now
    needs a form the interpreter can enter. A dying instance's Python
    `__del__` is called with the instance directly (a remembered class
    lookup, no bound method, no scratch dictionary), and the finalizer
    drain returns without a second drain when nothing was queued
    meanwhile. An async generator's `asend`, `aclose` and `__anext__`
    load as method forms and make their awaitable in compiled code.
    Against CPython: a constructor that names its own class 5.36 to
    1.68 times, a class counter bumped in `__init__` 5.35 to 2.43,
    `self.__class__.total += x` 2.47 to 1.62, `weakref.finalize` and
    its firing 4.40 to 2.10, `await g.asend(v); await g.asend(v); await
    g.aclose()` 2.93 to 2.30, and an instance with a `__del__` that
    stores 2.72 to 2.52. Reads of other attributes after a class store
    still resolve again (`Cfg.a = i; c.read()` 6.39 to 5.59): the
    per-site caches hold values and stay keyed on the full version.
  - A `match` statement left compiled code at its first pattern test:
    `MATCH_SEQUENCE`, `MATCH_MAPPING`, `MATCH_KEYS`, `MATCH_CLASS`,
    `GET_LEN` and an empty `UNPACK_SEQUENCE` had no lowering, so every
    `match` in a hot function ran its whole body interpreted. Each now
    has a helper that settles the common subjects in place (lists and
    tuples, dicts with plain keys, instances whose class supplies
    `__match_args__` as a tuple of names, the built-in classes that
    match themselves) and leaves the rest to the general operation. A
    `STORE_GLOBAL` likewise exited on every store; it now writes the
    module dictionary through a helper and keeps the load caches it
    doesn't touch. A class store that replaces a value with one of the
    same plain kind (a counter, a flag, a string) now keeps the method
    caches of every site that reads the class, which are keyed on a
    version only a change of binding advances, and keeps the leaf
    verdicts of its methods. A coroutine or generator function waited
    for tier 2 as a function called in a loop does, although it's never
    entered through a call; it now compiles after the short wait. A
    `TimerHandle` shares its base's slot layout, so `call_later` and
    `call_at` build one in place. Against CPython: a sequence `match`
    3.12 to 0.76 times, a mapping `match` 1.55 to 0.60, dataclass class
    patterns 1.96 to 0.83, `Shape(...)` patterns over a union of
    classes 2.21 to 0.93, built-in class patterns 2.94 to 0.96, a
    module-level counter (`global n; n += 1`) 2.17 to 0.77, a class
    counter with a method call beside it 2.43 to 1.73, a class flag
    flipped around a call 1.68 to 1.18, and `asyncio.wait_for` 3.05 to
    2.34. Reads of another class value right after a class store still
    resolve again (`Cfg.a = i; c.read()` 5.65 to 3.58).
  - `decimal` context operations ran as Python methods under a native
    `Decimal`: every `ctx.prec = n` was a Python `__setattr__` with two
    nested calls, `Context()` nine of them, and `Context.copy` stored
    its attributes in another order than `__init__`, which gave every
    copy (so every `localcontext()` block) a materialized `__dict__`
    that the arithmetic then read through its uncached path. The
    `setattr()` and `delattr()` builtins also materialized the
    `__dict__` of any instance they were called on (an eagerly
    evaluated lookup meant for names with lone surrogates), taking it
    off the split attribute layout for good. `Context.__init__`,
    `__setattr__`, `copy`, `clear_flags`, `clear_traps`, `Etiny`,
    `Etop`, `sqrt` and `fma`, `setcontext`, the signal mappings' item
    reads and writes, and `Decimal.sqrt` and `Decimal.fma` now have
    native halves that keep the Python method for anything they'd
    convert or raise on. The native `__setattr__` is one compiled code
    calls in place, as it calls `threading.local`'s, and `setattr()`
    reaches it the same way. A class whose own `__init__` is a native
    method gets its `__text_signature__` from that method, so `inspect`
    still reads `Context`'s signature. Big powers of ten come from a
    table made once. A new context's flags are `False` and its traps
    `True` or `False`, as the C module's are. `await f(...)` of a
    coroutine function that takes `*args` (an
    `async def __aexit__(self, *exc)`) runs the body directly, the
    surplus packed as the frame is bound. Against CPython:
    `with localcontext(): pass` 9.03 to 2.36 times, the
    `with localcontext() as c: c.prec += 2` pattern 9.01 to 2.56,
    `ctx.prec = n` 6.05 to 1.12, `setattr(ctx, "prec", n)` 16.7 to
    1.01, `ctx.copy()` 15.7 to 3.08, `Context(prec=10)` 24.3 to 4.00,
    `setcontext(ctx)` 3.31 to 1.09, `ctx.clear_flags()` 57.5 to 1.92,
    `ctx.flags[Inexact]` 13.1 to 1.32, `Decimal.sqrt` 15.1 to 0.43,
    `fma` beside three natives 6.04 to 0.59, arithmetic at 50 digits
    7.46 to 2.43, and an `async with` whose `__aexit__` takes `*args`
    1.78 to 1.34. A context's copy still costs three times CPython's
    (three objects, two mappings and an owner reference each way), and
    a keyword constructor call still leaves compiled code.
  - The `Decimal` methods past the arithmetic operators still ran as
    Python: `next_plus` copied the context and added through three
    Python layers, `exp`, `ln` and `log10` ran their integer series in
    Python big-int arithmetic, and the digit-string methods built their
    results a character at a time. `remainder_near`, `scaleb`, `shift`,
    `rotate`, the four logical operations, `next_plus`, `next_minus`,
    `next_toward`, `logb`, `number_class`, `compare_total`,
    `compare_total_mag`, `max_mag`, `min_mag`, `radix`, `exp`, `ln` and
    `log10` now have native halves on `Decimal` and on `Context`, and
    the constructor takes a `(sign, digits, exponent)` tuple natively.
    The transcendental three are the Python module's own algorithms
    (`_dexp`, `_dlog`, `_dlog10` and the series under them) carried over
    step for step, so a result agrees digit for digit; 180,000 generated
    cases match CPython's C module and the Python methods, flags
    included. A native method that replaces a Python one now keeps its
    docstring and its `__module__`, so `help` describes it and `doctest`
    finds its examples again (`test_decimal` runs 788 tests, up from
    767). `-x`, `+x`, `abs(x)`, `round(x, n)` and `divmod(x, y)` on a
    natively served value reach its method through a per-class cache in
    place of a class lookup a call. Against CPython: `next_plus` and
    `next_minus` 89.1 to 0.67 times, `next_toward` 73.8 to 0.87,
    `compare_total` with `max_mag` and `min_mag` 32.1 to 0.88, the
    logical operations 25.6 to 1.30, `remainder_near` 23.8 to 1.10,
    `scaleb` 22.8 to 0.15, `logb` with `number_class` 19.3 to 0.28,
    `shift` 17.6 to 1.43, `rotate` 16.8 to 0.95, `Decimal(tuple)` 14.3
    to 0.36, `exp` 4.97 to 0.71, `ln` 3.21 to 0.59, `log10` 2.75 to
    0.50, `divmod(x, y)` 1.79 to 1.01, the unary operators 2.12 to 1.39
    and `round(x, 2)` 1.59 to 1.12. A fractional power (`x ** y`) and
    the three-argument `pow` still run their Python code (1.9 and 5.6
    times).
  - A small function called back by a builtin (`map`, `filter`,
    `sorted`'s key, `reduce`) is evaluated without a frame, and compiled
    once warm. Two things kept the compiled form slow. Its in-line read
    of a global was guarded on the function object it was compiled for,
    so a lambda, which is a new function each time its expression runs,
    took the out-of-line read on every call; the guard is now the
    function's globals and builtins, which those functions share. And a
    call to another small function through a global went out of line to
    that function's uncompiled form: only method calls were compiled in
    line. A global callee that is a pure leaf is now compiled in line
    behind a check that the register still holds that function (a
    global's value arrives as a borrowed object, so the check reads its
    tag and payload). The comparison dispatch ran its value-subclass
    lanes on every pair of plain instances before reaching their own
    method; a pair with no payload now skips them. Against CPython, for
    a callback that calls a helper: `map` 1.10 to 0.62 times, `filter`
    1.33 to 0.92, `reduce` 1.20 to 0.75, `sorted(key=...)` 1.14 to
    0.83, `max` and `min` keys 1.12 to 0.77, `starmap` with
    `accumulate` 1.54 to 1.17, a `bisect` key with `groupby` 1.24 to
    0.98; a heap of instances with a Python `__lt__` 1.55 to 1.43, and
    `in`, `index` and `count` over instances with a Python `__eq__` 1.38
    to 1.30. A callback that isn't such a function (it loops, or takes
    keywords) still pays about 1,300 instructions of call layers around
    its compiled body.
  - `operator.itemgetter`, `attrgetter` and `methodcaller` as callbacks
    went through their own call for every item: three class lookups an
    item to recognize a `methodcaller` and find its method, and for a
    `map` stepped by a `for` loop the attempt was made twice. A drained
    `map` (`list(map(...))`, `"".join(map(...))`, `set(map(...))`) now
    reads the callback's shape once: a getter of one index, key or
    attribute name reads each item's part with no call, an attribute's
    place is remembered for a run of one class's instances, and a
    `methodcaller`'s method is looked up once per class. Stepped maps,
    `filter`, and `sorted`, `min` and `max` keys take a getter's part
    as a plain read (which `filter` could not take before, having to
    allow no side effects) and call a `methodcaller`'s leaf method in
    place. `getattr`, `hasattr` and `attrgetter` remember where a class's
    instances keep a name and read it there. Against CPython, over 40
    items: `list(map(attrgetter("x"), objs))` 1.86 to 0.98 times,
    `list(map(itemgetter(1), pairs))` 1.86 to 1.31,
    `list(map(itemgetter("k"), rows))` 1.46 to 1.10,
    `list(map(methodcaller("norm"), objs))` 2.79 to 1.31, a `for` loop
    over that `map` 4.14 to 1.81, `sorted(objs, key=methodcaller(...))`
    2.46 to 1.58, `filter` with a getter 3.21 to 1.78, `min` and `max`
    with getter keys 1.87 to 1.18, and `"".join(map(itemgetter(0),
    words))` beside `",".join(map(str, xs))` 2.47 to 0.81. A stepped
    `map` still costs about 300 instructions an item around its
    callback (`for v in map(itemgetter(1), pairs)` 2.36 times).
  - Set displays that unpack, truth tests through `__bool__`, and
    `chain` over adapters. `{*items, x}` adds a list's or tuple's
    natively hashed items to the new set in one pass instead of stepping
    an iterator over them. `any`, `all`, `filter(None, ...)` and every
    other truth test evaluate a plain class's leaf `__bool__` in place,
    with no call. `list(chain(map(...), map(...)))` drains each `map` or
    `filter` source through its own batch lane instead of stepping it
    through the general path. Against CPython, over 40 items:
    `[*L, i]; (*L, i); {*L, i}` 1.89 to 1.21 times, `any(ps); all(ps);
    list(filter(None, ps))` over instances with `__bool__` 2.47 to 1.27,
    and `list(chain(map(attrgetter("x"), objs), map(itemgetter(1),
    pairs)))` 3.69 to 1.06. Three iterator fixes came with it: `chain`
    stayed exhausted after its active source raised, where CPython's
    carries on with that source at the next step, and `batched` and
    `zip_longest` carried on after a source raised, where CPython's end
    for good.
  - Sequences by `__getitem__`, and `collections.abc.Sequence`. A class
    with `__getitem__` and no `__iter__` is iterated by a helper iterator
    whose `__next__` was a Python frame that called `__getitem__` in
    another. `zip`, `enumerate`, `map`, `reversed` and a `for` loop's
    slow lane now step that iterator natively (forwards and reversed),
    its two slots read in place, and a class once seen to be such a
    sequence gets its iterator built with no lookups and no `__init__`
    call. A `__getitem__` that is just `return self.items[key]` reads a
    list, tuple or dict field with no call at all, from these steps and
    from any compiled `obj[key]`; the list's own index miss ends the
    iteration without an `IndexError` being built, raised and caught.
    `Sequence.__iter__` is a generator (`v = self[i]; yield v; i += 1`):
    a generator whose loop has that shape steps on its suspended frame
    instead of being resumed, from its first item to its end, and stays
    a generator (its frame, `send`, `throw` and `close` see every step).
    Against CPython, over 40 items: `tuple(seq)` 2.46 to 1.03 times,
    `sum(seq)` 2.36 to 0.93, `x in seq` 1.82 to 0.99, `list(zip(seq,
    seq))` 4.38 to 1.49, `list(enumerate(seq))` 3.85 to 1.34,
    `list(reversed(seq))` 4.38 to 1.46, `set`, `max`, `min`, `any` and
    `all` together 2.41 to 1.09, and unpacking 2.46 to 1.07; a `for`
    loop over a one-item sequence 7.25 to 1.10. For a `Sequence`
    subclass: a `for` loop 2.74 to 1.12, `list(s)` 1.89 to 1.12, `in`,
    `index` and `count` 1.90 to 1.02, and a one-item loop 2.90 to 0.99.
    `UserList` stays at 1.66 (its `__getitem__` asks `isinstance(i,
    slice)` first, about 340 instructions through the general call
    lane), and a `__getitem__` that computes its item still pays about
    500 instructions a call around its body. One fix came with it:
    `reversed(seq).__setstate__(n)` now clamps `n` to the sequence's
    span and does nothing once the iterator is exhausted, as CPython's
    does.
  - Mappings written in Python that only wrap a dictionary are read as
    the dictionary they wrap (2026-12-03). A `collections.abc.Mapping`
    subclass whose `__getitem__` is `return self._d[key]` and whose
    `__iter__` is `return iter(self._d)` (and `collections.UserDict`)
    used to be copied, merged, spread and listed one Python call per
    key, through the mixin's `keys()` and the views' generators. For
    such a thin wrapper, `dict(m)`, `d.update(m)`, `{**m}`, `f(**m)`
    and `list`, `sorted`, `set` and the other builtins over
    `m.keys()`, `m.values()` and `m.items()` now read the wrapped
    dictionary directly. The rule is narrow on purpose: both methods
    must be those two bodies over the same exact `dict`, and `keys` and
    the views' `__iter__` must be the standard library's own, so
    nothing a program could observe is skipped; any other mapping keeps
    the full protocol, with the mixin's generator frames in its
    tracebacks. Along the way: `yield from d` steps a dictionary's
    iterator with no call; `m[key]` from a generator's native step
    takes the delegating read; a missing key caught by `except
    KeyError:` with no name bound and nothing run (`Mapping.get`,
    `Mapping.__contains__`) is raised without the `__getitem__` call
    whose frame nobody can see; the interpreter reads a field at a
    site that sees several classes from the site's per-class entries
    before the general lookup; `attrgetter`, `getattr` and key
    functions remember where instances keep a field whose class also
    holds a default for it (a dataclass field with a default); and
    `iter(obj)` makes a generator-function `__iter__`'s generator
    without the general call. Against CPython: `dict(m)` 4.35 to 0.15
    times, `{**m}` 3.04 to 0.16, `f(**m)` 2.61 to 0.38, `m == m2` 1.69
    to 0.81, `list(m.keys())` 4.13 to 1.07, `list(m.values())` 1.79 to
    0.60, `list(m.items())` 1.75 to 0.63, a `UserDict` mix 3.08 to
    0.39, `m.get` hits and misses 2.06 to 1.47, `key in m` 2.24 to
    1.65, `sorted(rows, key=attrgetter("x"))` over dataclass instances
    1.82 to 1.06 and `map(attrgetter("x"), rows)` 2.43 to 1.58, a
    one-item `yield from d` 6.19 to 4.88, and attribute reads at a
    four-class site in the interpreter alone 3.23 to 2.02. Two fixes
    came with it, each matching CPython: `dict(m)`, `update` and `**m`
    list every key before reading any value and never ask the
    mapping's length; and a `KeyError` from `m[key]` under `f(**m)`
    reads as the duplicate-keyword `TypeError`, while every other
    error, and every error under `{**m}`, passes unchanged. Still
    slow: a generator's create, first resume and last resume (a
    one-yield generator in a `for` loop is 2.2 times CPython's cost),
    and a `for` loop over a view (1.8).
  - Callbacks with defaults or keyword-only parameters, and
    `functools.partial` objects with keywords, are bound without the
    general argument binder when a builtin calls them (2026-12-03).
    `map`, `filter`, `sorted`, `max` and the other native loops used to
    send a callback such as `def f(v, scale=2, *, off=1)`, or
    `partial(f, scale=3)`, through the full call path for every item:
    a fresh argument vector, a keyword dictionary and a frame. A
    callback that needs no frame now has its defaults, keyword-only
    defaults included, bound in place and is evaluated in the loop; a
    `partial`'s stored keywords are matched by name against the
    function's parameters with no merged dictionary; a callback that
    does need a frame (a loop in its body) is bound by the short binder
    that fills defaults; and the second tier's direct entry takes
    keyword-only parameters, which it used to refuse. Callback plans
    are also compiled after 2,500 evaluations rather than 20,000: a
    compile costs about what 1,700 to 4,000 evaluations of the
    interpreted plan do. Against CPython: `list(map(f, xs))` with
    `f(v, scale=2, *, off=1)` 3.19 to 1.16 times, with
    `f(v, *, off=1)` 3.58 to 1.21, `sorted(xs, key=partial(f,
    scale=3))` 2.38 to 0.65, `list(map(partial(f, scale=3), xs))` 2.46
    to 0.67; for callbacks with a loop in the body, `map` with a
    keyword-only default 3.29 to 1.97, `map` over a `partial` 2.56 to
    1.57, `sorted` with a `partial` key 2.53 to 1.50, and calling the
    `partial` from a Python loop 3.00 to 1.98; and `len(obj)` with a
    Python `__len__`, between its 2,500th and 20,000th call, 1.44 to
    0.75. Two fixes came with it. `sys._getframe()` inside a compiled
    function that a native loop called answered the calling function's
    frame, and left a stale frame behind, when the caller's own frame
    hadn't been recorded yet; the caller's frame is now recorded first.
    And a compiled plan no longer keeps its function's code alive after
    the function is gone. One cost: the everyday battery's
    `decimal_fraction_ops` reads 1.4% more instructions, because two
    plans (`Rational.__float__` and `Fraction.__str__`) compile at
    their 2,500th run for 1.7 million instructions each and then run no
    faster than interpreted (their property reads and calls go through
    the same helpers either way), 2,000 runs before the case ends; the
    rest of the battery is unchanged (geometric mean 1.002). Still
    slow: a callback with a loop in its body is 2.0 times CPython's
    cost from `map` (the second tier's entry costs about 1,000
    instructions a call), and a plan whose work is all property reads
    and calls gains nothing from being compiled.
  - Generator bodies that unpack (2026-12-03). A generator whose loop
    unpacks each item (`for k, v in pairs: yield v`, `for i, x in
    enumerate(xs): yield i, x`, `for k, v in d.items(): yield k, v`)
    lost the in-place resume, because the native step didn't admit
    `UNPACK_SEQUENCE`; each `next` went through the registered resume
    instead. The step now unpacks an exact tuple or list of the right
    length, and stops untouched before anything else (another iterable,
    a wrong length), which the full resume then unpacks or raises for.
    And a body that no native step can run at all (one that calls a
    function on every item, say) is marked once when it's scanned, so
    each resume declines on one check instead of trying the step and
    backing out. Per 100 items against the previous build: an unpacking
    loop 115,000 to 80,000 instructions, an `enumerate` loop 167,000 to
    121,000, a `d.items()` loop 178,000 to 144,000, a method yielding
    `i, x` from `enumerate` 158,000 to 118,000, and `tuple(b for a, b
    in pairs)` 37,000 to 22,000 (half of CPython's cost). The
    battery and the fixtures are unchanged (geometric means 0.998 and
    1.000). Still slow: these loops are 2.0 to 2.4 times CPython's
    cost, and a body that calls (`yield str(x)`, `yield f(x)`,
    `yield x.method()`) 1.6 to 2.8 times. A call can't join the native
    step, which runs without the interpreter's switch and has no way to
    leave part-way with an error pending, so those bodies take the
    registered resume, about 360 instructions an item before the body
    does any work. The recursive `yield from` of a tree walk is the
    other generator gap (1.7 times CPython's cost on the
    `generators_tree` fixture's walk): its profile is flat, about 990
    instructions for each resume of a collapsed chain.
  - Attribute hooks and misses on subclasses of built-in types, and
    generator expressions feeding `all()`, `any()`, `sum()` and
    `str.join()` (2026-12-03). The `email` case of the everyday battery
    pointed at both: its token classes subclass `list` and `str`, look
    names up through `hasattr` and `__getattr__`, and fold themselves
    with `''.join(str(x) for x in self)`, `all(x.ok for x in self)` and
    `sum((x.defects for x in self), [])`. A missing attribute on an
    instance of a `dict`, `list` or `str` subclass used to search the
    payload's methods on every read; the miss is now one verdict per
    class and name. A `__getattr__` hook that isn't a frameless leaf is
    called directly from compiled code, with the site remembering that
    the class half of the lookup misses, and a leaf hook that reads
    `self[name]` works on a built-in subclass. An `AttributeError` that
    leaves such a hook now carries `name` and `obj`, as CPython's does,
    and the two are stored in place on the exception instead of in a
    side table. `all()` and `any()` take strings, containers and plain
    instances from the generator in place (an instance of a class with
    neither `__bool__` nor `__len__` is true on one verdict), and
    `sum(lists, [])` extends its total from each list. `str(s)` of an
    exact string is the string with no call, `str()` of a `str`
    subclass instance is its payload on one verdict, and a property
    read is tried before the other lanes of a slow attribute site.
    Against the previous build, in instructions per operation with
    CPython's figure in parentheses: `d.x` through `__getattr__` on a
    `dict` subclass 11,200 to 1,330 (1,240); the same on a `list`
    subclass 12,400 to 1,440 (1,210); a non-leaf hook on a plain class
    5,800 to 2,080 (1,800); `hasattr` of a missing name on a `list`
    subclass 7,600 to 1,370 (640); `all(x.v for x in parts)` 9,100 to
    4,600 (5,500); `all()` over a property 14,800 to 8,200 (7,100);
    `sum((x.defects for x in parts), [])` 17,000 to 8,300 (7,700);
    `''.join(str(x) for x in parts)` 16,800 to 13,000 (11,100); and
    `[str(x) for x in parts]` 10,900 to 7,200 (6,800). Exception
    subclasses also accept the keyword fields their bases define
    (`name` and `obj` for `AttributeError`, `name` for `NameError`,
    `name`, `path` and `name_from` for `ImportError`) and reject
    unknown ones with CPython's message. The battery and the fixtures
    are unchanged (geometric means 1.002 and 1.001). Still slow: a
    hook that raises (`hasattr` of a name the hook refuses) is 2.1 to
    3.3 times CPython's cost, most of it building and unwinding the
    exception; a generator expression that reads a non-leaf property of
    each item is 2.1 to 2.6 times; and `str.join` over a generator
    keeps a fixed cost of about 2,000 instructions.
  - Errors raised by built-in operations inside compiled code
    (2026-12-03). A sweep of 36 raise-and-catch shapes showed that an
    explicit `raise` already stayed in compiled code, but an error from
    a built-in method (`"abc".index("z")`, `[].pop()`), from a number
    operator (`1 // 0`, a negative shift count, zero to a negative
    power), from `len()` of an object without a length, from `next()`
    on an exhausted iterator or from a failing `assert` left it: the
    operation declined, the interpreter ran it again to build the
    error, and the loop re-entered compiled code at the handler. The
    method kernels now hand their error back with a status of its own,
    and the call site raises it in place, so the handler runs with no
    exit; an inlined body that can't raise there drops the kept error
    and declines as before. Integer division and the other number
    operators keep the error their first attempt built instead of
    computing it twice. `len()` of a number, `None` or a function
    answers its `TypeError` without a lookup of `__len__`; `next()` on
    a plain cursor at its end builds `StopIteration` directly; and
    `assert cond, message` builds its `AssertionError` in the
    constructor lane. `str(e)` and `format(e)` of an exception whose
    class keeps `BaseException.__str__` read `args` on one verdict per
    class. The common error constructors no longer find their class by
    name. Against the previous build, in instructions per
    raise-and-catch with CPython's figure in parentheses:
    `"abc".index("z")` 4,660 to 3,100 (2,280); `1 // (i - i)` 5,100 to
    2,960 (2,180); `len(5)` 7,650 to 4,560 (2,900); `next(it)` at the
    end 3,400 to 2,760 (1,820); a failing `assert` 3,800 to 3,000
    (1,930); and `str(e)` in a handler 4,360 to 3,710 (2,170). Four
    messages now match CPython's: `str.index`, `find` and `count` name
    themselves and the argument's type, the strip methods say "strip
    arg must be None or str", `divmod()` of operands that don't divide
    names `divmod()`, and `len()` names an instance's class. Still
    slow: every frame an exception leaves costs about 2,900
    instructions against CPython's 1,130, spread over some twenty
    functions with none above 270; and a plain `raise ValueError("x")`
    caught in the same frame is 2,970 against 1,820.
  - Exceptions that leave a compiled callee (2026-12-03). A callee
    entered directly from compiled code runs without a frame record
    until something asks for one, and a raise that left it was one of
    those things: the callee registered itself, the caller did too, and
    the interpreter's unwinder took both apart. A callee that raises
    while still unregistered is now unwound where it stands: its locals
    move into the shell its traceback entry keeps, the entry is linked,
    the record goes back to rest, and the caller sees the raise as if
    one of its own operations had failed, so its handler (or its own
    caller's) runs with no exit. A caller that has no frame record yet
    keeps the shell's back link pending until it gets one. Generators,
    inlined bodies, traced code, constructors' paired `__new__` and
    `__init__` runs, and a callee whose own handler covers the raise
    take the old path. An inlined body whose callee keeps raising now
    counts as an exit, so the site stops inlining it. On top of that,
    `hasattr(obj, name)` and three-argument `getattr` call a Python
    `__getattr__` hook directly and read its `AttributeError` as the
    answer: when nothing else holds the error, it's dropped with no
    traceback entry and the hook's locals are released at once, as
    CPython's own probe does. `next(obj)` calls a Python `__next__`
    directly, a hook's `AttributeError` keeps `name` and `obj` when it
    surfaces from a plain read, and `StopIteration` is built without
    the general constructor. In instructions per call, the previous
    build to this one with CPython's figure in parentheses: one raising
    frame under a `try` 6,430 to 5,190 (3,490); two frames 9,540 to
    6,570 (4,950); four frames with loops in their bodies 15,960 to
    11,430 (8,200); a raising `__init__` 7,350 to 6,170 (3,850); a
    raising `__eq__` 6,270 to 5,120 (3,400); `hasattr` on a hook that
    raises 8,670 to 3,530 (3,600); `getattr(h, "zz", None)` 9,830 to
    3,770 (3,670); `hasattr` on a hook that answers 3,030 to 1,280
    (1,340); and `next(it)` on a Python iterator at its end 9,380 to
    5,660 (3,480). The battery's `exceptions_ops` drops 7%. Still slow:
    a hook shaped `try: return self._d[name]` / `except KeyError: raise
    AttributeError(name)` registers at its own catch and takes the old
    path (`hasattr` on it 9,770 against 5,590); `next(obj)` without a
    default pays for a raising `__next__` twice (a side-effect-free
    attempt that declines, then the call); each unwound frame still
    costs about 1,400 instructions; and a raise caught in the same
    frame is unchanged.
  - `except` clauses that can't see their exception (2026-12-03). A
    clause such as `except KeyError: x = None`, `except (A, B): pass`,
    `except E: continue` or a bare `except:` with a body of constants,
    local reads and local stores has no way to look at what it caught:
    it binds no name, and nothing in its body can ask for the current
    exception, raise, or run other code. Such a clause, when it's the
    first of its `try`, now runs with nothing pushed and nothing built.
    A code object's handlers are classified once. At a raise, the
    classes the clause names are read through the handler's own
    `LOAD_GLOBAL` sites (or its closure cells or locals) and checked to
    be exception classes, the locals the body reads are checked to be
    bound, and the stack is cut and the body's few stores are done in
    place; execution resumes after the clause's `POP_EXCEPT`. Three
    places use it. A caught exception that nothing else holds is
    released after the body, as `POP_EXCEPT` would release it, with no
    traceback entry, no frame record and none of the handler's
    instructions run; the interpreter's catch does the same. A missing
    dict key, an index out of range, a missing attribute and a `raise`
    of an exception class or a fresh instance check for such a clause
    before the error is built, context chained or message formatted,
    and build nothing when one catches it. And a raise that leaves a
    callee entered directly from compiled code is swallowed at the
    caller's `CALL` when the caller's clause is blind, with no
    traceback entry or shell for the callee. The lane declines whenever
    the difference could show: under tracing or profiling, when a store
    in the body would release the last reference to an object that may
    have a finalizer (CPython runs that finalizer with the exception
    still current), when a class the clause names isn't an exception
    class, and when compiled code hasn't written its whole operand
    stack to the frame. `tests/regrtest/test_blind_except_clauses.py`
    checks the lane against CPython's answers for finalizers, weak
    references, rebinding of the caught class, nested clauses,
    closures and tracing. In instructions per iteration, the previous
    build to this one with CPython's figure in parentheses: `x = d[k]` under `except KeyError: x = None` 2,710 to
    1,040 (1,840); the same with `pass` 2,640 to 970 (1,850); with
    `continue` 2,680 to 850 (1,810); `xs[3]` under `except IndexError`
    3,000 to 950 (1,860); a tuple of two classes 3,050 to 1,100
    (2,190); a function shaped `try: return d[k]` / `except KeyError:
    return None` 4,500 to 1,330 (2,410); a missing attribute under
    `except AttributeError: pass` 4,710 to 1,880 (4,320); a raising
    callee under `except E: pass` 5,400 to 3,390 (3,370); and `raise
    ValueError("x")` caught in the same frame 3,020 to 1,910 (1,830).
    The battery's `exceptions_ops` drops 20%. Of the 2,764 handlers in
    the standard library, 37% have this shape. Not covered: clauses
    after the first, classes named by attribute (`os.error`), a bound
    but unused name, bodies with attribute reads, calls or augmented
    assignments, and errors the runtime's own functions build
    (`[].pop()`, `next(it)`, `int("x")`).
  - Sites that see a few classes, and loops the loop tier ran worse
    (2026-12-03). Two groups of fixes, found by timing one-line loops
    over objects of one, two and three classes. First, which tier runs
    a loop. The loop tier (tier 2) steps a list of objects at a cost per
    element that only typed work or a call it enters natively repays,
    and it already declined loops whose only call was to a short
    function it evaluates without a frame. That rule left out the
    smallest functions (`return o.a`, a constant, an argument), so `for
    o in xs: t += rd(o)` stayed in tier 2 at more than twice the frame
    JIT's cost; they're now counted like any other frameless callee.
    Tier 2 also burns one receiver class into a method call. A receiver
    of another class took a generic resolution and call of about 3,000
    instructions, every time, and nothing counted it: a loop
    alternating between two classes ran that way for good. Such misses
    now count toward the same call-density verdict that retires a loop
    making too many generic calls, and the frame JIT takes the code.
    Second, per-site caches that held one entry. A compiled attribute
    read kept one class's field position of its own beside the code's
    shared one, replaced on every miss, so a site alternating between
    two classes missed on every read; it now keeps three, the displaced
    one moving down, and resolves a `__slots__` member once per class
    instead of taking the whole miss chain and a lookup by name. A
    property site remembered one getter to run in place, and only the
    one its slot held first; it remembers two. A getter's own `self.a`,
    read for the second class, went through the general resolution; it
    now reads the position the site's polymorphic entries give, which
    hold `__slots__` members too. And a method call lowered in line
    guarded two receiver classes at most, the third taking a method
    load and an ordinary call each time while the last guard changed
    hands; it guards as many as the site recorded, up to four, and a
    site's classes are counted once each (the count used to add up the
    same class from three tables).
    `tests/regrtest/test_poly_field_slot_sites.py` checks these reads
    against CPython's answers for unset and deleted slots, a member
    replaced on the class, a subclass that declares the slot again,
    published dicts, `__getattr__` and `__getattribute__` hooks, a
    reassigned `__class__`, and one to seven classes at a site. In
    instructions per iteration, the previous build to this one with
    CPython's figure in parentheses: `t += rd(o)` over a list of
    objects 860 to 320 (560); `out.append(rd(o))` 920 to 540 (550);
    `[rd(o) for o in xs]` 935 to 340 (500); a call of a function with
    an object argument in a `range` loop 850 to 280 (635); a slot read
    in a loop over two classes 2,020 to 385 (555), and a plain
    attribute 470 to 235 (545); a slot read in a callee over two
    classes 1,180 to 420 (760), and over three 1,200 to 445 (850); a
    property over two classes 1,025 to 500 (910) in the loop and 1,320
    to 795 (1,120) in a callee, slotted 1,670 to 540 (920) and 1,950 to
    835 (1,130); a method call over two classes 1,770 to 330 (860) in
    the loop and, over three in a callee, 1,240 to 460 (1,175). Loops
    that tier 2 enters natively (scalar helpers, methods with loops of
    their own) are unchanged, and so are the bench fixtures and the
    suite (0.9996 and 1.0001 with the first change alone). Still
    slower than it should be: the second class at a property site runs
    its getter through the frameless evaluator where the first is
    lowered in line, and a site with more classes than its guards pays
    a method load and a call for each miss. One divergence found and
    left alone: a subclass that declares a base's slot name again
    shares the base's storage, where CPython keeps two.
  - A native adapter's call of a warm Python leaf function (`map(f,
    xs)`, `filter(f, xs)`, `sorted(xs, key=f)`, `max(xs, key=f)`)
    enters the function's compiled leaf code with its checks made in
    one place: the function's current code is a warm general leaf
    called with exactly its parameters, its frameless evaluations
    haven't given up, and no trace hook is set. A call the code
    declines counts as a miss and takes the full call, as before.
    `list(map(f, xs))` and `map(f, xs, ys)` over plain sequences step
    each item with one view of the cursor, release scalar items with
    no call, and run a two-source map of a Python function in bulk,
    as the builtin lane already did; `sum()` of a native adapter takes
    each step that runs no code straight, without the general
    iterator layers. The previous change's lane for a polymorphic
    attribute read also skipped a published dict's hint and scanned
    the other classes' entries on every read, which cost
    `csv.DictReader` 400 instructions a row; it now consults the hint
    first. `tests/regrtest/test_warm_leaf_adapter_callbacks.py` checks
    declined and raising items, a `__code__` swapped between drains
    and mid-drain, replaced defaults, `StopIteration` from the
    callback, unequal and strict sources, the same iterator given
    twice, generator sources, heap items, and a trace hook. On macOS,
    in instructions per item, the previous build to this one with
    CPython's figure in parentheses: `list(map(f, xs))` 959 to 777
    (767); `list(map(f, xs, ys))` 1,279 to 987 (862), and of a lambda
    1,379 to 988 (914); `sum(map(f, xs, ys))` 1,254 to 1,043 (779);
    `starmap` 1,160 to 1,068 (773); `list(filter(f, xs))` 1,069 to
    977 (731); `sorted(xs, key=f)` 907 to 824 (757); `max(xs,
    key=f)` 775 to 698 (742); a `for` over `map(f, xs)` 1,007 to 904
    (733); a `csv.DictReader` row 12,164 to 11,529 (12,215).
  - A decorator's wrapper that only forwards its arguments to its one
    free variable (`def wrapper(*args, **kwargs): return fn(*args,
    **kwargs)`, or `fn(*a)`), decided once per code object, runs as its
    target when that target is a pure leaf: a compiled call site caches
    it as it caches a frameless leaf, and `map()`, `filter()`,
    `sorted()` and the other native callers call the target in place.
    Nothing can observe the wrapper's missing frame: the target's
    evaluation declines anything that would raise (the full call then
    raises it through the wrapper, which the traceback names), and no
    trace or profile hook may be set. A keyword call of a
    placeholder-free `functools.partial` over a pure leaf (`p(x,
    c=1)`) binds the stored keywords and the call's by name, the call's
    overriding, and evaluates in place, with no `String` per keyword and
    no frame. A native callback that can't run as a pure call (a
    function whose body calls something) skips the pure lanes' probes.
    `tests/regrtest/test_forwarding_wrapper_callbacks.py` checks errors
    raised through the wrapper, a rebound or empty cell, a wrapper that
    calls itself, builtin, method and class targets, a replaced
    `__code__`, methods, keyword calls, and trace and profile hooks;
    `tests/regrtest/test_partial_leaf_keyword_calls.py` checks
    overrides, keywords naming positional parameters, missing,
    unexpected and duplicate arguments, declined operands, replaced
    code and keyword defaults, subclasses, placeholders and a trace
    hook. On macOS, in instructions per call, the previous build to this
    one with CPython's figure in parentheses: `partial(fk, b=5)(i,
    c=1)` 7,563 to 1,516 (3,287), and with the call overriding `b`
    7,480 to 1,505 (3,255); a `functools.wraps` wrapper called from a
    loop 2,331 to 822 (1,813); `list(map(wrapper, xs))` 3,805 to 1,150
    (1,794) per item, and over two sources 4,983 to 1,235 (1,919);
    `map()` over a callback with a loop 3,550 to 3,357 (1,635), and
    over one that appends to a list 2,833 to 2,651 (763). Still slower: a wrapper over a function that isn't a leaf runs both
    frames, and a callback with a call in its body pays tier 2's direct
    entry, about 1,000 instructions a call. One known divergence left
    alone: `super().__call__()` in a `partial` subclass passes the wrong
    first argument.
  - Keyword calls of builtin and `datetime` methods. A keyword call of
    a builtin type's method on its exact receiver whose keywords name,
    in order, the parameters after its positional arguments
    (`s.replace(a, b, count=1)`, `n.to_bytes(4, byteorder="big")`,
    `b.split(sep=b",")`, `s.expandtabs(tabsize=4)`) is its positional
    call: the receiver, positionals and keyword values already sit on
    the stack in that order, so the method's leaf body runs on them in
    place, as a positional call's does, with no keyword pairs built. The
    methods that already had a keyword half (`str.split`, `encode`,
    `splitlines`, `bytes.decode`) keep it. The keyword binder for
    registered native halves takes eight parameters instead of four, and
    `datetime`'s natives register theirs: `datetime.replace`,
    `date.replace`, `astimezone`, and `isoformat` of a `datetime` (`sep`,
    `timespec`) or a `time` (`timespec`), which before called the
    `_pydatetime` method whenever a keyword was given. The binder that
    remains for the others builds its argument list on the stack.
    `str.split`, `rsplit` and `bytes.split` now raise CPython's
    `TypeError`s for too many arguments and for a parameter given by
    position and by name (`s.split(",", sep=",")` returned a list).
    `tests/regrtest/test_builtin_method_keyword_positions.py` checks the
    methods, gaps and reordered keywords, errors and their messages, and
    the `datetime` keywords, `fold` and time zones. On macOS, in
    instructions per call, the previous build to this one with CPython's
    figure in parentheses: `dt.isoformat(sep=" ")` 22,681 to 2,052
    (8,760); `dt.isoformat(timespec="seconds")` 22,754 to 2,118 (9,674);
    `t.isoformat(timespec="minutes")` 9,542 to 1,508 (4,905);
    `dt.replace(hour=5)` 2,561 to 1,485 (1,288), and with two keywords
    2,884 to 1,544 (1,441); `b.split(sep=b",")` 2,866 to 1,629 (1,282);
    `s.expandtabs(tabsize=4)` 1,636 to 968 (866); `s.replace(",", ";",
    count=1)` 1,920 to 1,505 (1,353); `i.to_bytes(4, byteorder="big")`
    1,345 to 992 (1,060). The calls the existing keyword halves serve
    cost 1% to 6% more (`s.encode(encoding="utf-8")` 942 to 999 against
    CPython's 1,196) from the wider binder and the checks ahead of it.
    Still slower: a keyword call that maps to positions still pays about
    400 instructions in `CALL_KW`'s helper and the checks over a
    positional call compiled code makes directly.
  - Dict displays that merge and then list pairs, and `bytes` of text.
    In `{**d, "k": v}` the compiler builds the listed pairs into a
    second dict and merges it into the first; compiled code now puts
    the pairs straight into the merged dict, in order, a listed key
    replacing a merged one's value in place, with no second dict. Each
    key, a `str`, a machine `int` or a finite `float`, probes the dict
    natively; a stored key of another kind with an equal hash (`True`
    against `1`), a dict watcher, or a target that isn't an exact dict
    leaves both steps to the general path. `bytes(text, encoding[,
    errors])` and `bytearray(...)` of the same arguments encode through
    `str.encode`'s leaf for UTF-8, ASCII and Latin-1 and their aliases,
    where before they took the general constructor; text a codec can't
    encode, other codecs, and keywords still take it, so errors and
    handlers are CPython's. `tests/regrtest/test_dict_merge_then_pairs.py`
    and `tests/regrtest/test_bytes_from_text_codecs.py` check order,
    repeated and equal keys of mixed types, released values, other
    mappings, codecs, error handlers, subclasses and keywords. On macOS,
    in instructions per iteration, the previous build to this one with
    CPython's figure in parentheses: `{**d, "d": 4}` of three keys 2,760
    to 1,854 (1,691); with two pairs, one replacing, 3,135 to 2,040
    (2,101); of twenty keys 3,750 to 2,710 (2,370); `bytes(s, "utf-8")`
    4,721 to 991 (1,286); `bytes(s, "latin-1")` of non-ASCII text 4,035
    to 1,176 (1,328); `bytearray(s, "ascii")` 4,212 to 1,329 (1,835).
    Still slower: `{**d}` copies the table at its exact size, so the
    first listed key regrows it, and the empty display dict costs about
    120 instructions to build.
  - Exponent formatting, tier-2 instance comparisons, `dict(zip(text,
    ...))`, and code-cache page drops on Linux. A float in exponent form
    (`format(x, ".3e")`, `"%e"`, `E`, and the `g` forms that choose it)
    took Rust's exact formatter, whose fast half fails often (`3.14159`
    to four digits) and whose bignum fallback costs over a thousand
    instructions; its digits now come from 128-bit integer arithmetic,
    as fixed-point already did: the float is `m * 2**e` exactly, so
    `x * 10**k` is an exact fraction whose floor gives the digits,
    rounded half to even on the exact remainder, the decimal exponent
    estimated from the binary one and settled on the digit count. Up to
    17 significant digits of magnitudes from about `1e-20` to `1e38` take
    it; others take the shortest digits where those settle the rounding,
    else the old formatter. `tests/regrtest/test_float_exponent_format.py`
    checks the result against the exact value rounded with `Fraction`,
    and 200,000 random floats in 19 formats matched CPython's output
    byte for byte. A comparison in a loop tier 2 compiles, of a plain
    instance whose class's comparison method is a warm pure leaf (a
    dataclass's `__eq__` or ordering), now evaluates the leaf on the
    operands where they are, as the frame JIT's comparison site does,
    instead of the general rich comparison
    (`tests/regrtest/test_tier2_instance_compare_leaf.py`).
    `dict(zip(keys, values))` built in one step only from lists and
    tuples; a string source now joins them, each character a
    one-character string, the iterators left where the general zip
    leaves them (`tests/regrtest/test_dict_zip_text_sources.py`). On
    Linux the frozen code cache dropped its mapping's pages after every
    function body it read, so the next read faulted them back in; it
    now drops them every 64 reads, as macOS already did, which cuts
    start-up (`weavepy -c pass`) from 12.6 to 10.7 ms and the everyday
    battery's `argparse_ops` by 5%, `logging_ops` by 5% and
    `email_html_ops` by 2% (container medians of 15 interleaved runs)
    for 0.3 MB more peak memory at start-up and 2 to 4 MB in the larger
    runs. On macOS, in instructions per iteration, the previous build to
    this one with CPython's figure in parentheses: `format(x, ".3e")`
    4,008 to 1,801 (3,226); `"%.6e" % (0.1 + 0.2)` 4,179 to 3,124
    (3,210); `f"{z:.2E}"` 2,525 to 1,780 (3,029); `format(y, ".4g")`
    3,818 to 2,076 (2,450); `a == DC(1, 2)` of a dataclass in a tier-2
    loop 4,470 to 3,407 (2,627); `a < OD(1, i)` of an ordered one 5,000
    to 4,063 (3,187); `dict(zip("abc", L))` 5,576 to 3,983 (4,201); of
    ten characters 10,208 to 6,445 (7,146); `dict(zip(L, text))` 10,368
    to 6,631 (7,221). Still slower: constructing the dataclass in a
    tier-2 loop, which most of that comparison loop now is.
  - One-character replacements, `dict(d, k=v)`, sort keys read from a
    dict, `list(islice(...))`, and the dict-subclass merge rule. A sweep
    of 66 common one-line operations against CPython (instructions per
    iteration under Callgrind) found these four the furthest behind.
    `s.replace("o", "0")`, one ASCII character for another, listed every
    match before building the result; it now copies the text once and
    changes each match in place, as CPython's `replace_1char_inplace`
    does (`tests/regrtest/test_str_replace_one_byte.py`). `dict(d, k=v)`
    of an exact dict went through the class call, a keyword vector of
    owned strings and a scratch dict; a compiled call now copies `d`'s
    table once and puts each keyword's name in with the native probe
    (`tests/regrtest/test_dict_copy_with_keywords.py`).
    `sorted(xs, key=d.__getitem__)` and `key=d.get` of an exact dict
    called the leaf half once an item; the keys now come from one view
    of the table (`tests/regrtest/test_sorted_dict_value_keys.py`).
    `list(islice(src, stop))` over a source whose steps run no code (a
    `count`, `cycle`, `chain` or plain cursor) took each item through the
    general collector and its end through two declined steps; the items
    up to the stop now come in one pass and the end is set where the
    general step sets it, the source let go
    (`tests/regrtest/test_islice_list_drain.py`). Checking `dict(D(...))`
    against CPython turned up a merge-rule difference: CPython's
    `dict_merge` reads a dict subclass's table whenever the subclass
    keeps dict's `__iter__`, whatever its own `keys` and `__getitem__`,
    but `dict(x)`, `dict(x, k=v)`, `{**x}`, `f(**x)`, `d.update(x)` and a
    subclass's construction from `x` called an overridden `keys()` or
    `__getitem__`; they now read the table under CPython's rule
    (`tests/regrtest/test_dict_subclass_merge_rule.py`). Still different:
    `d | x` and `d |= x` read the table of a subclass that overrides
    `__iter__`. On macOS, in instructions per iteration, the previous
    build to this one with CPython's figure in parentheses:
    `S.replace("o", "0")` 1,350 to 907 (1,285); `dict(D, extra=1)` 4,349
    to 2,168 (1,806); `sorted(D, key=D.__getitem__)` of nine keys 8,495
    to 6,572 (5,123); `list(islice(count(), 5))` 6,137 to 4,887 (3,562).
  - Wide integers, one-byte splits, tuple sort keys, and two-item
    `itemgetter`s. Arithmetic on integers past 64 bits whose operands and
    result fit 128 (`+`, `-`, `*`, `//`, `%`) runs in native 128-bit
    arithmetic instead of promoting both sides to arbitrary precision.
    `bytes.split` of a one-byte separator counts the matches with
    `memchr` to size the list, then cuts the pieces between them. Sorting
    by tuple keys compares string and integer elements directly rather
    than through the generic equality and ordering protocol, and
    `itemgetter(a, b)` and `itemgetter(a, b, c)` build their tuple from a
    fixed array. On macOS, in instructions per iteration, the previous
    build to this one with CPython's figure in parentheses: `(I * I * I)
    // 12345` of a nine-digit `I` 2,672 to 1,811 (about 1,550); `B.split(b"
    ")` 3,902 to 3,416 (about 3,400); `sorted(PAIRS,
    key=itemgetter(1, 0))` of nine pairs 20,785 to 12,563 (15,670).
  - Interpreter paths found by sweeping one-line cases with both JIT
    tiers off, where warm-up code runs, and the `json.loads` key memo.
    The interpreter's fused call of a small pure function first checks
    that the whole argument run is plain loads ending in the `CALL`, so a
    keyword call or one with a computed argument no longer scans the run
    and declines (about 110 instructions a call). Reading `obj.__dict__`
    remembers, per class version, that the class's instances read their
    own dict, instead of looking up `__getattr__` and `__dict__` by name
    on every read. `xs[a:b] = ys` with literal bounds, which compiles to a
    store of one slice constant, splices in the interpreter's leaf arms
    instead of the full step. A contiguous list slice and the starred
    middle of an unpacking copy their items in bulk. The JSON decoder
    files each key under its own randomized string hash, computed once and
    kept on the new key for the dict insert, instead of SipHashing it
    twice more in a separate set. On macOS, in instructions per
    iteration, the previous build to this one with CPython's figure in
    parentheses, interpreted: `fd(i, b=3)` 1,335 to 1,178 (about 655);
    `OB.__dict__.get("zz", 0)` 2,083 to 1,663 (about 720); `a = L[:];
    a[2:5] = [0]; del a[0]` 4,562 to 3,731 (about 2,250). With the JITs
    on: `json.loads` of a three-key object 16,146 to 15,833 (about
    15,100).
  - Constructors in tier 2, fresh instances' fields, and two container
    methods. A loop that both builds an instance and compares it
    (`DC(i) == DCI`) is one tier 2 compiles, and its constructor call went
    through the generic `instantiate` and a lean `__init__` frame, about
    2,000 instructions more than the frame JIT's. Tier 2 now builds an
    instance whose `__init__` only stores its parameters as the frame JIT
    does, filling the fields in place with no `__init__` frame. Reading a
    field of a fresh instance (`P(i).a`), whose release is its last, took
    the slow helper's ten other checks before the same field read; that
    read now comes first, and every early answer of the slow helper runs
    a finalizer or a weak reference's callback the release queued before
    the next instruction (a polymorphic site's answer ran `__del__` late).
    `array` subscripts and `len()` read the buffer where the array holds
    it, with no count taken, and `OrderedDict.move_to_end(k, last=False)`
    renumbers a run that is a good share of the table in one pass over
    its slots. On macOS, in instructions per iteration, the previous
    build to this one with CPython's figure in parentheses: `DC(i) == DCI`
    of a dataclass 4,692 to 2,842 (about 2,900); the same of a plain class
    with its own `__eq__` 5,492 to 3,289 (about 3,050); `t += P(i).a`
    2,268 to 1,519 (about 1,500); `t += D(i).a` through
    `super().__init__` 3,353 to 2,907 (about 2,200); `OD.move_to_end(k);
    OD.move_to_end(k, last=False)` 2,730 to 2,515 (about 1,550); `AR[3] +
    AR[-1] + len(AR)` 1,994 to 1,871 (about 1,000).
  - Dict displays with instance keys, and the gate a dict subclass's
    `__missing__` raises over builtin lookups. `typing.NamedTuple`
    evaluates its annotations under `annotationlib`'s `_StringifierDict`,
    whose `__missing__` may serve builtin names, so builtin reads take
    their slow paths while it is registered. It stayed registered for
    good: the stringifiers it makes hold it in a cycle, and the table's
    own reference kept any collection from freeing it. Meanwhile a pure
    leaf's builtin reads declined, and 64 declines revoke a leaf for
    good, so a frozen dataclass defined before a `NamedTuple` lost its
    pure `__hash__` (`hash((self.a, self.b))`) and every hash of it ran a
    frame. An owner is now dropped once no function or frame holds its
    dict, however many hold the owner itself (code runs with the globals
    only through one), and the gate prunes every 32nd ask rather than
    every 1,024th. The frame JIT's `BUILD_MAP` also takes instance keys
    whose `__hash__` is a pure leaf, while no two keys' hashes agree,
    instead of leaving the compiled code. On macOS, in instructions per
    iteration, the previous build to this one with CPython's figure in
    parentheses, in a script that defines a `NamedTuple` after the
    dataclass: `{FZ(i % 7): 1}` 9,604 to 5,647 (about 5,400);
    `hash(FZ(i, 1))` 6,091 to 4,671 (about 5,250).
  - In-memory streams' set-up and teardown, and `math.gcd` and
    `math.lcm` of machine words. Every stream allocated a
    lock for its descriptor syscalls and two strings for its name and
    mode, and its destructor settled a `.buffer` sibling and flushed
    staged bytes through borrow-checked cells. The lock is now made at
    its first use, which an in-memory stream never reaches; built-in
    names and modes are kept as static strings; and the destructor of a
    stream with no descriptor, nothing staged, and no sibling returns
    after clearing its weak references. `gcd` of words ran its binary
    GCD in 128-bit arithmetic, and `lcm` built big integers for every
    argument; both now stay in 64-bit words while the result fits one.
    Also fixed: `os.fdopen(fd).name`
    read back as a `property` object instead of `fd`, as `open(fd)`
    reports it. On macOS, in instructions per iteration, the previous
    build to this one with CPython's figure in parentheses:
    `b = io.BytesIO(); b.write(b"abc"); b.getvalue()` 3,295 to 2,720
    (about 1,955); `math.gcd(i, 360) + math.lcm(4, 6)` 2,982 to 1,197
    (about 1,480).
  - Typed buffer reads, wide encodings, and string slices in compiled
    code. `list(struct.iter_unpack(...))` stepped its iterator once per
    chunk through the full iterator protocol; a collecting container now
    reads every chunk still to come in one pass while the iterator's
    class keeps its own methods. `view[i]` of a 1-D view with a simple
    format (`memoryview(b).cast("I")[i]`) left the frame JIT at every
    read, since only plain byte views had an in-place arm; it now reads
    the element in place when freeing the view runs no code. `s.encode`
    to UTF-16 or UTF-32 by a common spelling took the full codec path,
    which normalized the name twice; the leaf encoder now takes them.
    A string slice with whole-number bounds and no step (`x[:8]`) is cut
    in the compiled code's subscript helper instead of the generic
    container path, and `isinstance` and `issubclass` call a metaclass's
    plain-function `__instancecheck__` or `__subclasscheck__` (as
    `typing.Protocol`'s is) without building a bound method. Also fixed:
    a `struct.iter_unpack` iterator over a `bytearray` keeps it from
    being resized until the iteration ends, as CPython's holds its
    buffer. On macOS, in instructions per iteration, the previous build
    to this one with CPython's figure in parentheses:
    `list(struct.iter_unpack("<I", buf))` of 10 items 13,986 to 7,319
    (about 5,670); `memoryview(buf).cast("I")[3]` 5,726 to 3,583 (about
    2,500); `"héllo".encode("utf-16")` 2,268 to 753 (about 950);
    `str(uuid)` about 10,300 to 9,400 (about 6,700).
  - Text that's already normalized, and typed `lru_cache` hits.
    `unicodedata.normalize` and `is_normalized` decomposed and recomposed
    every string; they now answer CPython's quick check first, from
    per-form bitsets over the Basic Multilingual Plane filled 256 code
    points at a time, and return the input itself (a `str` subclass's as
    a plain `str`) when it passes. The full path skips the database for
    code points too low to decompose or carry a combining class. A
    `typed=True` `lru_cache` wrapper's call (`fnmatch`'s pattern cache)
    built and hashed its key tuple in the full wrapper; the native probe
    now keys up to four positional arguments and their classes in place,
    as it keys an untyped wrapper's. On macOS, in instructions per
    iteration, the previous build to this one with CPython's figure in
    parentheses: `unicodedata.normalize("NFC", "café")` 3,773 to 613
    (about 814); `is_normalized("NFC", "naïve résumé")` 9,034 to 692
    (about 1,050); NFD of `"café"` 2,278 to 2,143 (about 1,920);
    `fnmatch.fnmatchcase("module_x.py", "mod*.py")` 6,178 to 3,950
    (about 3,750).
  - Container dunders read as values, and a few bytes and str methods.
    The compiled attribute read of an exact `list`, `dict`, `set` or
    `str` declined every dunder name, so `quoter = d.__getitem__` went
    through the full handler, which made the frame real and sent the
    function's return down the slow path; the container protocol's
    methods (`__getitem__`, `__setitem__`, `__delitem__`, `__contains__`,
    `__len__`, `__iter__`) now bind in place as the full read binds
    them. `map(d.__getitem__, xs)` over a dict or a dict subclass
    (`urllib.parse.quote`'s byte quoter) finds each item in the table
    with the native probe, leaving a miss to the full call (and a
    subclass's `__missing__`). `b.endswith(tuple)` copied each
    candidate into a new buffer and declined the leaf half;
    `s.expandtabs()` copied its arguments and grew its output a
    character at a time. On macOS, in instructions per iteration, the
    previous build to this one with CPython's figure in parentheses:
    `b"abc.txt".endswith((b".py", b".txt"))` 1,171 to 523 (about 716);
    `"a\tb\tc".expandtabs(4)` 1,276 to 844 (about 1,030);
    `urllib.parse.quote("a b/c?d")` 16,412 to 15,771 (about 11,300).
  - Bounded deques built from long sources, and short format specs.
    `deque(items, maxlen=n)` and a bounded deque's `extend` copied every
    item of a list or tuple in and then trimmed the excess one `popleft`
    at a time, each reading the deque's slots again; the items the bound
    would trim at once are now left out (the source still holds them),
    and the rest of the excess goes in one cut, oldest first. A format
    spec of up to 24 bytes is parsed from a stack buffer rather than a
    collected vector, and the `%` type appends its sign in place. Also
    fixed: a width with the `%` type now counts the sign, as CPython
    does (`format(0.1, "010.3%")` is `"00010.000%"`, not
    `"000010.000%"`). On macOS, in instructions per iteration, the
    previous build to this one with CPython's figure in parentheses:
    `collections.deque(range_list_of_20, maxlen=5)` 13,025 to 6,013
    (about 6,350); `"{:.2%}".format(0.256)` 3,120 to 2,737 (about
    2,730).
  - Floor division and modulo with a negative operand in compiled pure
    functions. The leaf plans and the interpreter's leaf integer path
    computed `//` and `%` of machine ints only when both operands were
    non-negative, so a sort key such as `lambda x: (-x % 3, x)` declined
    every call and ran each key as a full Python call. Both now floor
    the quotient and give the remainder the divisor's sign, as CPython
    does, for any signs (a zero divisor and `-2**63 // -1` still take
    the full operation). On macOS, in instructions per iteration, the
    previous build to this one with CPython's figure in parentheses:
    `sorted(range_list_of_20, key=lambda x: (-x % 3, x))` 67,419 to
    34,555 (about 39,330); `sorted(..., key=lambda x: -x % 3)` 50,690 to
    19,526 (about 20,950).
  - Iterator methods loaded by name. Reading `__next__` or `__iter__`
    off a native iterator (`enumerate`, `iter(list)`, `reversed`) built
    a new closure and bound method every time, so the call site's method
    slot never settled and compiled code left at every `it.__next__()`.
    The read now binds the kind's memoized method, which the slot keeps,
    and the frame JIT's per-kind method cache covers native iterators. A
    `map`, `filter`, `zip` or exact `itertools` object, which no
    per-kind cache covered, now finds its type's native method in the
    site's slot by the type's version. On macOS, in instructions per
    iteration, the previous build to this one with CPython's figure in
    parentheses: `enumerate(L).__next__()` 5,264 to 2,111 (about
    1,800); `iter(L).__next__()` 4,610 to 1,432 (about 1,050);
    `itertools.cycle(L)`'s `it.__next__()` 5,184 to 1,045 (about 670);
    `zip(L, L).__next__()` 5,484 to 2,913 (about 2,600);
    `map(abs, L).__next__()` 4,969 to 2,573 (about 1,870).
  - Iterator steps called as methods, and a few builders. A native
    iterator's `__next__` and an exact `itertools` object's (whose leaf
    half only took the instances that wrap one) now step in place when
    the step runs no code, so `nx = it.__next__; nx()` and
    `it.__next__()` skip the full native call. `bytes(range(n))`
    computes its bytes from the range rather than listing its ints
    first; `list(islice(...))` with a bound sizes its list once; a loop
    over a tuple built in place whose items are lists or tuples of plain
    values (`for xs in ([1, 2], [3])`) frees it in compiled code rather
    than leaving at its end; `str.join` of a native iterator
    (`"".join(reversed(s))`) skips the generic call's checks, and an
    empty separator writes nothing between parts; `bytearray.hex()`
    reads the buffer without exporting it. On macOS, in instructions per
    iteration, the previous build to this one with CPython's figure in
    parentheses: `itertools.cycle(L)`'s `it.__next__()` 1,074 to 567
    (about 670); a bound `nx()` of it 921 to 354 (about 420);
    `iter(L).__next__()` 1,489 to 1,212 (about 1,050);
    `bytes(range(10))` 4,618 to 3,459 (about 2,760);
    `list(islice(count(), 5))` 4,947 to 4,726 (about 3,610);
    `"".join(reversed("abcdef"))` 4,110 to 3,660 (about 3,380);
    `bytearray(b"abc").hex()` 2,298 to 1,627 (about 1,760).
  - Collections constructors without their Python bodies. `OrderedDict(d)`
    of an exact dict whose keys hash natively copies the dict's table
    whole for both the payload and the order, and
    `OrderedDict.fromkeys(xs)` of a list, tuple or string returns that
    constructor's result over `dict.fromkeys(xs)`, where it used to make
    an empty instance and call `update`. The checks behind `list(od)`,
    the native constructor's `__init__` test, and the deque test that
    `list()` makes of every instance are remembered per class version.
    Classes with a native constructor can now list its parameter names,
    so a call that names them in order (`deque(xs, maxlen=5)`) builds
    natively too, rather than running `deque.__init__`. `math.isclose`
    of two floats or ints at the default tolerances compares them at
    once. On macOS, in instructions per iteration, the previous build
    to this one with CPython's figure in parentheses:
    `list(OrderedDict.fromkeys(W))` 25,166 to 12,382 (about 11,100);
    `deque(L, maxlen=5).appendleft(i)` 8,921 to 2,761 (about 6,900);
    `math.isclose(1.0, 1.0000001)` 695 to 497 (about 590).
  - Draining loops that step a cursor in place. A builtin callee with a
    native half (`len`, `str.lower`) mapped or used as a sort key over a
    list, tuple or range calls that half per item and steps the source's
    cursor directly, where each item used to take the full iterator step
    and call. `str.lower()` and `str.upper()` of an ASCII string with
    nothing to change return the string itself. A generator resting in
    `yield from` over a list's, tuple's or range's cursor, drained by
    `sum`, `any`, `all`, `list` or `set.update`, hands runs of up to 256
    items straight to the consumer with no yield and resume between
    them. `set(xs)` of a list, tuple or range steps its cursor in place,
    and an instance's hash checks for `Enum.__hash__` only after finding
    the class's memoized `__hash__`, so other classes skip the enum
    test. On macOS, in instructions per iteration, the previous build to
    this one with CPython's figure in parentheses:
    `sum(g(10))` of a `yield from range(n)` generator 7,220 to 5,873
    (about 5,440); `set(VS)` of ten slotted instances with a Python
    `__hash__` 18,044 to 17,035 (about 14,700);
    `sorted(W, key=str.lower)` 8,826 to 7,759 (about 7,900);
    `list(map(len, W))` 6,122 to 5,629 (about 4,510).
  - Tuple comparisons in comparison methods without the tuples. A leaf
    plan that builds two tuples of one to three items and compares them
    (`return (self.x, self.y) < (o.x, o.y)`, as `dataclass(order=True)`
    writes its methods) now compares the items directly: the first
    tuple's op is dropped, the ops between move up past its items'
    registers, and the second becomes one comparison op, which settles
    two unequal leading ints in line and anything else in a helper with
    the plain tuple comparison's rules. Fusion needs straight-line code
    between the two tuples, no jump target there, and no store into a
    local the first tuple read. On macOS, in instructions per iteration,
    the previous build to this one with CPython's figure in parentheses:
    `sorted(VS)` of ten slotted instances 35,101 to 19,259 (about
    33,700); `min(VS)` 18,956 to 11,896 (about 15,200); `sorted` of ten
    two-field `order=True` dataclasses 37,543 to 21,802 (about 37,400),
    of three-field ones 42,363 to 25,700 (about 41,000).
  - Heaps, list comparisons, membership by `__eq__` and directory
    entries without the generic paths. `heapq.heappush` and `heappop`
    have native halves that compiled code calls in place: they dry-run
    the comparisons a sift would make (ints, floats, strings and tuples
    of them), then move the items, and decline untouched for anything
    else. The leaf-plan fusion of two freshly built tuples now takes
    list literals of one to three items too (`[self.x, self.y] <
    [o.x, o.y]`). `x in seq` and `seq.count(x)`/`seq.index(x)` of an
    instance whose `__eq__` is a short pure method resolve it once and
    call it on each member of the item's own class. An `os.DirEntry`
    keeps its attributes in its class's shared layout, laid down at
    once in one order, and `scandir` builds each entry's path text by
    joining the directory to the validated name instead of building a
    path, validating it, and copying it. On macOS, in instructions per
    iteration, the previous build to this one with CPython's figure in
    parentheses: `heappush` into an empty list 1,482 to 1,175 (1,025);
    a push and pop on a 1,000-int heap 3,109 to 2,066 (4,979), on a
    500-tuple heap 4,327 to 3,239 (8,943); filling and draining a
    four-item heap 7,616 to 5,057 (5,371); comparing two lists of
    instances 116,567 to 24,814 (57,155); `in` over instances with a
    pure `__eq__` 6,203 to 5,612 (5,455). Under callgrind on Linux,
    `os.listdir`, `os.walk` and a `scandir` pass over the benchmark
    directory went from 802,000 to 607,000 instructions (CPython 3.13
    377,000).
  - Constructors without their generic halves. Compiled code enters a
    class whose `__init__` runs in a frame (neither store-only nor a
    leaf) as it enters a function: a stamp on the class says the
    verdict holds for its version, the callee's tag picks the
    constructor entry, which allocates the instance and binds it as
    `self`, and the record hands it back in one step when `__init__`
    returns `None`, its function released in place. An exception class
    with a Python `__init__` qualifies too, its `args` seeded from the
    call at allocation as `BaseException.__new__` seeds them, and
    compiled code's call of `BaseException.__init__`
    (`super().__init__(msg)`) stores the new `args` in place. An
    `__init__` that stores through a property's setter or another data
    descriptor is settled as no store-only build, and a leaf `__init__`
    that keeps declining loses its leaf verdict, so warm callers stop
    trying both before entering it framed. Compiled direct entries take
    callees with `*args` (and no `**kwargs` or keyword-only
    parameters), moving the surplus into the tuple, so
    `__init__(self, *args)` qualifies too. `object.__new__(cls)` called
    inside a running `__new__` allocates in place. A Python `__new__`
    whose whole body is `return object.__new__(cls)`, after an optional
    `if cls is X: cls = ...` (`pathlib`'s paths), no longer runs: while
    `object` and `X` still resolve where they did (read by position
    under the namespaces' stamps), the call binds positionally and
    nothing observes calls, the class goes by a second plan with
    `object.__new__` in its place, so its `__init__` takes the
    store-only, leaf and direct paths. When `cls is X` holds for the
    class called (`Path(...)`), a reassignment that only reads names and
    module attributes and compares strings is read once, and the call
    becomes a call of the subclass it picks when that subclass's
    `__new__` is the same function. The pick stands while each value the
    reading read is still where it was and the same object, so a
    module-level loop, whose stores move the value epoch, rechecks a few
    entries instead of reading the reassignment again. A class whose
    instances need a finalizer doesn't take the constructor entry, and
    an entry declined after the allocation (a collection fell due) puts
    the call back as it was. On macOS, in instructions per iteration,
    the previous build to this one with CPython's figure in parentheses:
    raising and catching an exception whose class has an `__init__`
    5,445 to 3,630 (3,544); a constructor storing through a property
    setter 2,998 to 2,097 (1,898); `B("x")` with
    `__new__(cls, *args, **kwargs)` returning `object.__new__(cls)` and
    `__init__(self, *args)` 5,039 to 2,208 (3,273), a subclass of it
    5,030 to 2,156 (3,289); the same with a positional `__new__`
    3,907 to 1,644 (2,789); `__init__(self, *args)` alone 2,804 to
    2,088 (1,791).
  - Module-scope and `with` loops in compiled code, and constructors from
    the class's slot. A module's body (or `exec(code, g)`) compiles: with no
    namespace in front of its globals, `LOAD_NAME` is a global's load
    through the same cache, filled by a probe of the globals and then the
    builtins, and `STORE_NAME` is a global's store; a frame with a namespace
    of its own (a class body, `exec`'s locals) leaves both to the core loop.
    A class whose calls build store-only is stamped at its version, and
    compiled code's class dispatch builds the instance itself, the call done
    without the general call's helpers. An instance the constructor entry
    makes for a framed `__init__` has room for its class's names before
    `__init__` runs, so its stores append in line, and an in-line store of a
    container into an instance the collector doesn't track yet tracks it
    through a small helper and stays in line; that tracking puts the
    instance in the young set directly. A loop tier 2 carves out of its plan
    for an opcode it never compiles (a `with` block's `LOAD_SPECIAL`),
    whether it compiled the function's other loops or nothing, goes to the
    frame JIT at the loop's first trigger instead of after sixteen (about
    80,000 iterations interpreted). On macOS, in instructions per iteration,
    the previous build to this one with CPython's figure in parentheses: at
    module level, a constructor call 3,040 to 1,657 (1,625), a function call
    1,328 to 417 (1,076), a method call 1,595 to 721 (1,064), an attribute
    update 999 to 513 (848); in a function, `A(i)` storing one attribute
    1,647 to 1,368 (1,229), a dataclass constructor 2,014 to 1,431 (1,554),
    a constructor that builds and appends to a list 2,724 to 2,418 (1,832);
    `with cm:` on a Python context manager in a loop 2,929 to 1,023 (1,207),
    and after a numeric loop tier 2 compiled 3,191 to 1,022 (1,531).
  - A store into an instance's field skips the write barrier's tracking
    check for any value of the nine atomic tags (`None` through `str`), not
    only numbers; a loop whose function is large enough that tier 2 waits
    for its whole body's budget goes to the frame JIT at the first trigger
    instead of counting sixteen; a generator resting in a `yield from`
    whose delegate is itself in one collapses the chain instead of resuming
    lazily level by level (an `await` chain keeps the three-deep lazy
    resume). On macOS, in instructions per iteration, the previous build to
    this one with CPython's figure in parentheses: a tree walk of
    `yield from child.walk()` 6,005 to 5,103 per value (1,987), two levels
    of delegation 1,383 to 1,318 (847), a `__slots__` constructor storing a
    `str` 1,842 to 1,603 (1,324) and one calling a function for its second
    field 1,853 to 1,637 (1,451).
  - A blind `except` clause (one that never looks at its exception, see
    above) may add, subtract or multiply ints or floats in its body
    (`except KeyError: missed += 1`): the run-time check computes the
    body's numbers, an overflow or any other operand declining. A subscript
    whose dict misses or whose index is out of range under values still
    pending below it (`t += d[k]`, `f(x, d[k])`) raises in compiled code,
    the pending values written out on that path only; so does a division
    by zero of two numbers (`t += i // z`), which before left for the core
    loop to compute again and build a second exception. `d.pop(k)`'s
    native half raises the `KeyError` of a key the dict doesn't hold
    instead of declining at each of three tiers. Compiled code's
    `WITH_EXCEPT_START` warms a pure `__exit__` with no native body yet
    (`contextlib.suppress`'s), so it's entered directly once warm. And
    tier 2 no longer panics lowering a store whose value never got a type
    (`x = 1 + d[k]` where the subscript only ever raised): it declines the
    function. On macOS, in instructions per iteration, the previous build
    to this one with CPython's figure in parentheses, each caught by an
    `except` clause adding one to a counter: `raise ValueError` 3,010 to
    1,324 (2,022), `t += d[i]` with `except KeyError: pass` 2,863 to 1,228
    (2,011), `max(i, d[i])` 3,944 to 1,911 (2,291), with a `finally` 3,891
    to 1,899 (2,496), `t += i // 0` 5,509 to 3,036 (2,640), `d.pop(i)`
    4,127 to 2,528 (2,283), `with suppress(KeyError): t += d[i]` 8,360 to
    6,490 (5,252).
  - A finished call releases its argument cells in one pass over its
    locals: each local slot's cell comes from a slot-to-cell index built
    with the code's constants, where it searched the cell list for every
    local (`typing._eval_type`, with six argument cells and fifteen
    locals, spent 800 instructions there). And a blind `except` clause
    whose body has no arithmetic is checked as it was before arithmetic
    bodies were admitted, the arithmetic check running out of line, so
    `except KeyError: pass` pays nothing for it. On macOS, in instructions
    per iteration, the previous build to this one with CPython's figure in
    parentheses: `typing.get_type_hints` of a small class 101,307 to
    98,870 (68,230), `except KeyError as e` 6,319 to 6,219 (3,824),
    `getattr(o, name, default)` of a missing name 5,687 to 5,566 (4,525).
  - In an inlined body, a global read that an attribute read follows
    (`Strength.REQUIRED`, a class constant) is one helper call: the
    constant the attribute site's stamp holds for that class, at its
    version, lands on the stack, where the global's read and the
    attribute's were two calls. When the stamp doesn't hold (the global
    rebound, the class changed), the helper pushes the global's value and
    the attribute read runs as before. Deltablue reads such constants in
    every constraint's methods: on macOS its fixture went from 1,192M to
    1,146M instructions (-4.0%), with about 1% fewer cycles.
  - A loop whose only Python calls are small pure leaves (64 instructions
    or fewer) now counts as short when tier 2 measures its iterations, as a
    loop with no calls did: the frame JIT puts such callees in line where
    tier 2 runs them through the leaf evaluator. Code whose loops ran 16
    iterations or fewer a call skips tier 2's framed entry in the core loop
    too, not only from compiled callers, and tier 2's element-step rule no
    longer counts a small pure leaf's call as typed work. Polymorphic
    split-field reads (a site that sees two to four classes) have helpers of
    their own: the class version picks the position among the site's three
    entries and its code's field slot, straight off the instance's split
    values, where every read took the monomorphic helper's miss chain. A
    `for o in objs: t += o.pick()` step over 16 objects went from 34,317 to
    8,026 instructions a call (CPython 14,445), `o.total()` from 28,655 to
    8,130 (13,814), and deltablue's fixture from 419M to 411M instructions
    on macOS (-2%).
  - `os.DirEntry`'s `is_dir()`, `is_file()`, `is_symlink()` and `inode()`
    have fast halves that compiled code calls in place, reading the entry's
    cached kind and inode off its split fields, and a followed link's kind
    comes from the entry's cached `stat()` result, as CPython's does, where
    each call ran `fstatat` again. A pass over 10 entries calling `is_dir()`
    went from 7,846 to 4,752 instructions (CPython 3,951), `is_symlink()`
    from 7,583 to 4,894 (3,485).
  - Code generation reads each IR instruction's operands from one flat
    use list that liveness analysis builds as it numbers the blocks, where
    every query rebuilt them from the instruction's argument ranges; a
    block's instruction list starts with room for eight, and lowering
    reserves IR tables for the inlined callees' instructions too. An inlined
    body's fused global-and-attribute read keeps its attribute site's stamp
    slot as an address, where each read looked the slot up. Code generation
    for deltablue's fixture (work 50, under callgrind) went from 140M to
    133M instructions, and the whole run from 1,019M to 1,007M (-1.3%).
  - Instance attribute lookups by name find a split dict's entry by the
    name's cached hash, whose filter answers a name no instance of the class
    set (a method name, the usual miss) without comparing every key: the
    leaf read's instance-dict probe (configparser's parser objects hold some
    25 attributes, and a miss cost 272 instructions), `getattr` and
    `setattr` by name. A dunder read off a class classifies the name once
    where it asked the same table twice; a type-cache miss walks the MRO's
    dictionaries through guard-free views; and a lock's native state is
    read off its first slot without comparing the slot's key. Under
    callgrind configparser's battery case went from 966M to 957M
    instructions and argparse's from 640M to 631M; on macOS configparser
    reads -0.6% and threading_queue -1.5%.
  - Compiled reads of a property on a slotted class (`pathlib.PurePath`'s
    `name`, `parent` and `_tail`) call the cached getter first, where they
    probed every slot and field lane before reaching it. A slot member the
    site saw unset at the class's version raises its `AttributeError` at
    once, without walking the miss chain. A registered callee that returns
    with a lean shell retires the shell in place rather than going through
    the core loop's return, and a list, dict, set or str receiver's miss
    asks the builtin attribute table first. Under callgrind `Path.name`
    went from 26,295 to 22,703 instructions, a slotted property over a
    property from 13,743 to 10,136, and an unset slot's caught miss from
    6,711 to 5,350; on macOS the battery's `pathlib_ops` reads 0.92 of the
    previous build's instructions.
  - A class attribute that holds a module (`pathlib`'s `parser`, read
    three times a path parse) is a class memo compiled code reads in line,
    while no module has a class of its own. `cls(*args)` of a natively
    served class (`datetime(*args)` in `_strptime`) builds the value in
    place rather than exiting compiled code. A slot member that compiled
    code proved unset raises without asking again whether the name is
    missing, and only a member unset in the laid-out block counts (a
    natively built `Decimal` keeps its fields in another form). The
    interpreter's attribute site skips its resolution for a property whose
    getter the site cached, a Python class method read off its class is
    cached at the site as a native one is, and iterating an instance whose
    `__iter__` is a Python function no longer looks the name up to test
    for an `OrderedDict`. Under callgrind `Path.name` went from 22,703 to
    20,497 instructions, `datetime(*args)` from 4,386 to 1,387, an unset
    slot's caught miss from 5,350 to 4,890, an interpreted property read
    from 1,604 to 953, an interpreted `Cls.method()` of a class method
    from 2,035 to 1,742, and `iter()` of a class with a Python `__iter__`
    from 1,980 to 1,663; on macOS `pathlib_ops` reads 0.95 and
    `datetime_time_ops` 0.94 of the previous build's instructions.
  - `iter(callable, sentinel)` returns a native `callable_iterator`
    rather than an instance of a frozen Python class. It keeps CPython's
    semantics: the type's name, no constructor, the sentinel on the left
    of the comparison, a `StopIteration` from the callable ending the
    iteration, re-entrant exhaustion, and `__reduce__` through the
    current builtins' `iter`. Its steps call a Python callable through
    the pure-callback lane when they can. A dotted `attrgetter("a.b")`
    walks its parts in place instead of declining to the full call.
    Under callgrind building `iter(f, 0)` went from 2,054 instructions to
    597 (CPython's is 623), a step over a Python callable runs about
    twice as fast, and a dotted `attrgetter` call went from 3,012 to
    1,301.
  - `__import__(name)` of a module that's already imported is answered
    in place by compiled code; it used to leave compiled code on every
    call, since the in-place lanes refuse the VM's own intrinsics. Under
    callgrind the call went from 4,326 instructions to about 940.
    Natively loaded modules' specs now carry `_initializing = False`,
    as CPython's do, so `getattr(module, "__spec__", None)` and the other
    module dunder reads stay in a callee's leaf half instead of
    registering the whole `importlib.import_module` chain for direct
    calls; `import_module("os")` went from 8,437 instructions to 4,992.
    The `import` audit event now fires only when a module is loaded, not
    for a `sys.modules` hit (as in CPython), so the cached lanes no
    longer decline while an audit hook is installed. `__import__` with
    a relative level and a non-dict `globals` raises CPython's
    `TypeError`.
  - A `threading.local` read in compiled code calls the class's native
    `__getattribute__` first instead of trying every lane for the
    default lookup before it (1,616 instructions to 687 under
    callgrind). Closing an `os.scandir` iterator (`close()`, `__exit__`,
    or exhaustion) drops its entries and leaves its finalizer nothing to
    do, so its death no longer queues a `__del__` that sent `with
    os.scandir(...)` loops back to the interpreter; `for` loops keep the
    iterator itself and step it in place. `for i, (x, y) in
    enumerate(zip(xs, ys))` builds each zip pair fresh, which the
    unpacking takes apart in place rather than copying the items out of
    the zip's reused result (10% fewer instructions for the loop).
  - `itertools.pairwise` over a list, tuple, or range cursor builds each
    pair in place, its first step included (12,400 instructions per
    loop to about 6,000 under callgrind). A named tuple's field read
    tries the field lane first in compiled code (885 to 517). `for`
    loops over `struct.iter_unpack` read each record off the buffer and
    release the export at the end without raising `StopIteration` (7,500
    to 5,600), and `sum()` of an integer `array` adds the machine
    integers straight off its buffer (4,300 to 2,500). `map`, `filter`,
    `starmap`, and `groupby` over a plain cursor report their end
    natively when releasing the source runs no code, which now covers
    `str` and `bytes` cursors and tuples of scalars (`starmap` 5,900 to
    5,200, `groupby` 15,100 to 13,900). The `os.scandir` check that
    batch 6 added to every instance `for` step tests the class name
    before its thread-local read, and `weakref.ref()`'s support check
    walks the MRO without copying it.
  - `for row in csv.reader(lines)` keeps the reader itself and reads each
    record as its `__next__` would, the end reported without
    `StopIteration` (12,249 instructions per loop to 6,861 under
    callgrind; CPython takes about 7,470), and the reader's state dict
    is built without probing each key. `bound.__contains__(x)` of a
    `frozenset`, `set`, or `dict` tries the native table probe first
    (903 to 673). A pure helper's read of a class constant through an
    instance (`self.version` in `ipaddress`'s `__contains__`) answers
    from the value the site remembered for the class's version, without
    the general read or a second lookup to decide what to cache (`ip in
    net` 3,848 to 2,384, against CPython's 2,290).
  - A compiled read of an attribute that a Python data descriptor or a
    `functools.cached_property` answers tries the descriptor first once
    the site has seen it, ahead of the instance-dict lanes (a cached
    property's read 5,880 to 4,812). `zlib.crc32` and `zlib.adler32` of
    `bytes` or a `bytearray` run in place (1,178 to 651), and
    `"".join(map(d.__getitem__, s))` of an exact dict over a string, bytes,
    tuple, or list joins the looked-up strings with no adapter stepped
    (`urllib.parse.quote` 14,967 to 10,967). A slot read stays in line at
    a site that has seen only one class, even after a polymorphic table
    was made for it (`dataclasses.replace` 16,687 to 16,168). The proof
    that an instance doesn't shadow a class value now belongs to each
    remembered class rather than to the site, so a later class at a dead
    one's address can't inherit it.
  - `itertools.tee` builds its shared buffer and branches directly, with
    the registry pruned only now and then, and `list()` of a branch drains
    the shared core in place; a branch whose source is a plain cursor
    reports its end natively and lets the source go (a tee-and-drain loop
    32,500 to 14,200 instructions under callgrind). `compress` and
    `zip_longest` end natively over `str`, `bytes`, and `range` cursors
    as well as lists and tuples (7,170 to 6,493 and 9,261 to 6,891).
    `math.dist` of two plain lists or tuples of up to 16 numbers runs in
    place (2,062 to 746), and `dataclasses.astuple` copies a tree of plain
    values, exact containers, and nested dataclasses natively, as
    `asdict` already did (17,140 to 5,037). `str.translate` of ASCII text
    whose table maps to ASCII strings of any length stays on the
    byte-by-byte path (`re.escape` 5,107 to 3,516).
  - A function now counts as a leaf callee with up to 128 bytecode
    instructions, its exception handlers included, rather than 64:
    `statistics._exact_ratio`'s two `try` blocks had kept it off the
    leaf path, so `map(_exact_ratio, xs)` paid a full call per item
    (37,900 to 20,300 for ten items; `statistics.mean` of ten ints 95,900
    to 84,400). `int.as_integer_ratio` of a small int skips the
    big-integer round trip, and `type` as a `groupby` key answers the
    class directly. `urllib.parse.urlsplit` calls `_checknetloc` only for
    a non-ASCII netloc, and `tee()`'s general fallback moved to its own
    function: each body held a loop that never ran, which keeps the frame
    JIT waiting for tier 2 for about 38,000 calls (lowering that wait was
    a battery wash, so such loops move to helpers instead).
  - More bodies lose a loop that most calls never run: `copy.copy` now
    goes through a shallow twin of `_reconstruct` whose item and slot
    loops are helpers (a plain instance's copy 20,759 to 14,915 over its
    first 4,000 copies, and a little faster for good), and the same split
    applies to `inspect.unwrap` (every `signature()` call),
    `configparser`'s `_unify_values` (every `get()`), the `Counter`
    tally's Python fallback, and `typing._eval_type`. A scan of the
    battery now finds no function left waiting for tier 2. A compiled
    read of a `datetime` value's field goes to its packed state first
    when the class keeps the default `__getattribute__` (`td.days` 742
    to 503, against CPython's 478), and constructing a `timedelta`
    subclass that overrides a field with a property no longer fails.
    `ContextVar.reset` and stores into a context no longer flag pending
    work after every call, which had made compiled code leave the loop
    each time, and `set`, `reset`, and `Context.run` check their receiver
    and read their slots by the native layout (a set-and-reset pair
    4,744 to 3,504; `ctx.run(len, s)` 1,562 to 1,344).
  - Calls that spread a dict into a compiled function stay on the direct
    path. `f(*args, **kw)` and the forwarding shape `f(x, **kw)` bind the
    callee's parameters by name and run its native code directly, as a
    keyword call already did; before, they went through the core loop,
    which made the calling function register its frame and finish
    through the slow return (a two-level `f(x, **kw)` forwarder 4,982 to
    3,720 instructions a call). A plain class called that way
    (`self.__class__(**changes)`) makes the instance and enters its
    `__init__` the same way, so `dataclasses.replace` drops from 14,091
    to 12,280. A merged dict that only the call holds becomes the
    callee's `**kwargs` itself when every key lands there (`g(**d)` 4,635
    to 3,169), and `x, = s` of a one-item set or frozenset unpacks in
    place (`posixpath.commonpath` of two paths 28,600 to 25,300).
  - A method wrapped in `functools.lru_cache` and called through an
    instance (`self.f(x)`) loads the wrapper with the instance as its
    first argument, remembered at the call site, instead of building a
    bound wrapper through `__get__` on every call: 8,777 to 1,461
    instructions a call (CPython 1,060). `operator.methodcaller` with
    stored keywords reads its three fields once and calls a native
    method's body directly, and `str.split`, `rsplit`, `splitlines` and
    `expandtabs` with keywords run in place (`methodcaller("split",
    sep=",")(s)` 4,580 to 2,508). `bisect` and `insort` of an exact list
    whose items compare natively search in place (`insort` 2,074 to
    1,816), `abs()` of a complex number answers directly (1,933 to
    483), `isinstance` with a tuple of classes finds the object's class
    once, and a generic alias's class takes one walk of its fields
    (`typing.get_origin` and `get_args` 10,939 to 6,331), and
    `csv.writer` with no dialect arguments shares the default dialect
    (20,821 to 13,639 for a writer and two rows).
  - An `int` or `bool` stored in a float array (`array("d").append(j)`
    in a loop over `range`) is converted natively instead of through the
    Python setter's full conversion: building an eight-item array 72,418
    to 9,306 instructions (CPython 11,515). `str.format` writes a field
    that is only a name (`{}`, `{0}`, `{name}`) of an exact `str` or
    `int` straight into the result, borrows its template instead of
    copying it, and reads a `.attr` trailer on a plain instance in place
    (`"{} {}".format(i, "a")` 3,412 to 988, a four-field template 5,539
    to 2,990, `"{0.x}-{0.y}".format(p)` 7,635 to 4,808).
    `dict(enumerate(xs))` over a list or tuple takes the counts as keys
    with no pair built (8,052 to 5,260). A class whose metaclass's
    `__call__` is a Python function is called as that function from the
    start, and the check for an enum's member lookup remembers the last
    class that isn't one (`Meta.__call__` forwarding to `super()` 7,756
    to 6,844). `attrgetter("a.b")` splits and interns its steps once
    (1,916 to 1,451).
  - `os.scandir` finds the `DirEntry` class once per directory instead
    of once per entry and builds each entry's path with one join, so a
    pass over a directory that only touches each entry costs 133,759 to
    125,786 instructions. `lru_cache` matches a class or instance key by
    identity before any comparison (`typing.List[int]` 3,619 to 3,345).
    `list()` or `tuple()` of a `filter`, `islice`, `accumulate`, or
    sliding-window adapter collects it natively in one call
    (`list(filter(None, l))` 3,531 to 2,602). An unbound builtin method
    such as `str.isdigit` knows which exact value type it owns when it's
    built, so a call with an exact receiver tests one tag
    (`any(map(str.isdigit, words))` spends 39 instructions per item in
    the check instead of 52).
  - A builtin subclass's `append`, `pop`, `copy`, `reverse`, dict views,
    and `str` case methods take compiled code's native-method lane, which
    runs the method's body on the instance's native value, instead of
    failing the fused call and then loading and calling the method (a
    list subclass's `l.append(1)` loop 1,023 to 682 instructions an
    iteration, CPython 576). `datetime` plus or minus a `timedelta` builds
    the result from the packed fields whether or not it crosses a day,
    moving only the day when it stays in the month (1,476 to 1,067,
    CPython 760). `map(f, group)` over a `groupby` group with a pure
    callback steps it natively, and `list(group)` drains a group under a
    pure key function in one call, so the loop in `statistics._sum`
    costs 108,000 instructions over 40 ints instead of 149,000.
    Dropping a builtin that no registry tagged skips a locked lookup
    through a filter of tagged addresses, and `weakref.ref` looks for a
    reusable reference without building a list of the target's slots
    (`weakref.ref(o)()` 2,775 to 2,660).
  - A loop-free function taking an object, such as a binary tree's
    recursive `insert`, no longer enters tier 2's native code from the
    interpreter or the frame JIT. Each native level built a callee
    context, pins and buffers, so the frame JIT's direct calls run the
    same recursion in a third of the instructions (a 10-key tree's
    inserts and in-order walk 5,705 to 1,972 an iteration, CPython
    1,839); tier 2's own loops still call such a function natively. A
    `type(x).__name__` site that sees several classes reads the name
    through `type`'s getset at once, rather than after the generic class
    read's lanes miss (a `getattr(self, "visit_" + ...)` visitor 33,634 to
    28,745, CPython 22,068). `get` on a `dict` subclass runs on its native
    dict (723 to 390, CPython 577). `del l[::2]` compacts the list in place
    (4,704 to 3,499, CPython 1,973), a slice store of the same width
    replaces items in place (`l[2:5] = [7, 8, 9]` 1,628 to 1,335, CPython
    1,142), and `sum(map(len, words))` steps a pure builtin over the
    source directly (6,194 to 4,933, CPython 2,947).
  - A tier-2 loop no longer calls natively into a loop-free function that
    takes an object and calls itself: the interpreter path hands the
    recursion to the frame JIT (a loop summing `count(tree)` over 60
    nodes 2,269 to 827 instructions a node, CPython 807), while other
    object-taking callees, such as a counter's `bump` method, keep the
    native call. An interpreter remembers the leaf kinds of the last four
    builtins it called rather than one, so a dispatch table's
    `handlers[op](a, b)` over `operator.add`, `sub` and `mul` no longer
    looks each one up in the registry (3,471 to 3,194, CPython 2,284). A
    class attribute read whose site memoized the class, missed only
    because a store moved the class's version (`K.count += 1` in
    `__init__`), reads the class again ahead of the other receivers'
    lanes (3,059 to 2,898 a construction, CPython 2,668), and a class's
    name read skips comparing its remembered string, which can't change.
  - A generator whose body is only `for x in it: yield x` over a list,
    tuple, range or dict's keys (the usual `__iter__` written as a
    generator) steps its loop's iterator on its suspended frame, storing
    `x` as the body would, instead of resuming its native code for each
    item; the check comes first in the resume, with a list's item read
    in line. A loop over such an `__iter__` with 100 items costs 336
    instructions an item, from 548 (CPython 243 on macOS). The
    generator's end is taken there too when nothing else holds the
    iterator. Tracing, a materialized frame or a shared iterator's end
    take the ordinary resume. `math.fsum` of a list or tuple of plain
    numbers sums the items where they are, with its partial sums on the
    stack while 32 fit, instead of copying the values into a vector and
    growing another for the partials (224 to 145 instructions an item,
    CPython 204).
  - A plain `zip` ends in its pure step when its first source is a
    list, tuple or str cursor at its end, exhausting that cursor so a
    shared iterator stays ended; before, the step declined and the
    general path ran, and a plain loop over `zip(it, ...)` could leave
    `it` able to see items appended later (CPython's doesn't). A fused
    `for j, (x, y) in enumerate(zip(...))` loop takes that end in place
    instead of leaving compiled code, and `enumerate` of a native
    adapter or a generator builds through the pure constructor. On
    macOS a four-item `for j, (x, y) in enumerate(zip(a, b))` loop costs
    1,930 instructions an item, from 2,706 (CPython 1,310), and a
    one-item loop 5,383 a run, from 7,602 (CPython 3,638).
  - `{**a, **b}` merges under plain views of the two dicts instead of
    borrow guards, the first copy keeping room for five entries (as
    CPython's smallest table does) so the second merge doesn't grow it,
    and the second stamping the target once instead of per key: 908 to
    614 instructions a merge on macOS (CPython 383). A `bytearray` or
    `frozenset` method site caches its builtin method by the receiver's
    kind, as a tuple's or a `bytes` object's does, and compiled code
    skips the fused `x.m(...)` helper that declines such receivers;
    `bytearray.append` pushes under a plain view. `ba.append(j)` costs
    559 instructions, from 732 (CPython 564). List comparison and dict
    `|` read their operands under plain views too (`==` over two
    four-item lists 587 to 458, CPython 466), and `str.splitlines`
    sizes its result for a dozen lines up front, as CPython's split
    results do.
  - `getattr(obj, name)` of a plain class value the instance doesn't
    shadow answers from the class once the instance misses, instead of
    probing the instance a second time, and an instance's split
    attributes are read under a plain view: `getattr(k, "a")` costs 846
    instructions on macOS, from 1,191. A fused `for k, v in d.items()`
    loop takes the view's end in place (its dict let go, as the unfused
    step lets it go) instead of stepping it again through three helpers,
    603 instructions an item from 673 (CPython 668). `dict.setdefault`,
    `__getitem__`, `__setitem__` and `pop` called as methods work under
    plain views of the dict.
  - `sorted` and `list.sort` of machine ints alone, with no key, sort
    the items in place unstably (equal ints can't be told apart), and
    the general call dispatches `sorted`, `sort`, `getattr` and
    `hasattr` in its first `match` instead of after some 35 to 60 name
    comparisons: `sorted` of five ints costs 388 instructions on macOS,
    from 491 (CPython 430). `min` and `max` of a list or tuple scan its
    items where they are instead of copying them first (120 from 169
    for five ints), and `heappush`, `heappop`, `bisect.insort`,
    `set.add`, `dict.get`, `sum`, `any` and `all` work under plain
    views (`sum` of ten ints 27 from 46).
  - Tier 2 consults a compiled code's loops again five to eight back
    edges after a consultation that landed on a loop it holds no entry
    for, instead of a fixed eight. A loop nest whose back edges repeat
    with a period that divides a multiple of eight (a five-item
    comprehension inside a loop: six back edges a pass) landed every
    consultation on the inner loop, never entered the compiled outer
    one, and ran interpreted while the frame JIT left the code to
    tier 2. `[j * 2 for j in t]` over a five-item tuple inside a loop
    costs 407 instructions an item on macOS, from 945 (CPython 412),
    and `[j for j in range(5)]` 644 from 928 (CPython 446). `range()`
    of machine ints builds without big-int conversions, in tier 2's
    pure constructor lane too. `xs.extend(range(n))` fills the list in
    one step in the frame JIT's kernel (297 instructions an item for
    five from 857, CPython 360), and `xs.extend(gen)` of a fresh
    generator with a simple body drains it by its fast steps (996 from
    1,409, CPython 925). `set()` of instances whose Python `__hash__`
    and `__eq__` evaluate as leaves places each by its leaf hash
    (about 1,550 from 1,850 for five). `s.split(sep, n)` runs in the
    frame JIT's kernel (1,092 from 1,505, CPython 1,204), `ljust` and
    `rjust` of short ASCII strings build on the stack, and the general
    call dispatches `extend` and `join` in its first `match`.
    `random.choice`, `random.shuffle` and `ChainMap` lookups work
    under plain views.
  - The same operations in other code shapes. A function with no
    method call never recorded the builtin types it called (the note
    read a cache table that only a method site allocated), so its
    compiled `bool(x)`, `int(s)` or `tuple(xs)` took the general call
    for good; the note allocates the table now, and a one-argument
    `bool`, `int`, `float`, `str`, `tuple` or `list` site answers the
    common argument shapes before the constructor's arm walk:
    `bool(xs)` costs 320 instructions on macOS, from 525 (CPython 427),
    `int(f)` 301 from 488 (CPython 445), `tuple(xs)` 653 from 860
    (CPython 525), and `callable(f)` in such a function 406 from 938.
    `bytes(list_of_ints)` fills its buffer straight from the list (291
    from 1,017, CPython 434). A module or class body with loops no
    longer waits for tier 2, which has no lane for its name-scope loads
    and stores and says so only after an analysis budget in proportion
    to the body's length: a `while` loop at the top of a
    600-instruction module costs 666 instructions a pass, from 1,495
    (CPython 1,510). A loop that tier 2 rejected, or holds no entry
    for, goes to the frame JIT at its next hot trigger instead of after
    sixteen: one long `main()` run once reaches compiled code after
    about 105,000 iterations of a simple loop, from 240,000. Dict `==`
    compares by position while both dicts list the same key objects in
    the same order (502 from 865 for four keys, CPython 729), a list
    slice with constant bounds builds in the frame JIT's subscript
    helper (`xs[::2]` 865 from 1,077), `bytes.find` of a bytes needle,
    `strip`, `upper`, `lower` and a one-byte `replace` skip their
    argument parsing and temporary buffers (`replace` 779 from 1,437,
    CPython 982), set union sizes its result once, and `dict.clear`
    and list `+` work under plain views.
  - Warm-up in wall time. On eight short standard-library workloads
    (`pathlib`, `logging`, `urllib.parse`, `argparse`, `fnmatch`,
    `configparser`, `difflib`, `inspect` loops of 40 to 100 ms) steady
    state is within 5% to 15% of CPython's instruction count, but the
    first few hundred iterations take about twice CPython's time: the
    code runs interpreted until a function has been called about 2,000
    times, and only 10 to 20 functions compile in such a run. While the
    code generator's worker thread is idle, the frame JIT now compiles a
    function at a quarter of that heat (about 500 calls, or 50
    iterations of a loop), if the function isn't one tier 2 may still
    take: `pathlib` 30.1 ms from 35.6, `urllib.parse` 33.3 from 40.2,
    `configparser` 86.0 from 95.2, `logging` 24.2 from 26.2, the other
    four within 3% either way; 4% to 7% less at four times the
    iterations, and 5% to 12% more on four of the eight at a quarter
    (1 to 3 ms: code compiled just before the run ends). The lane is off
    on a one-core machine, and a busy worker or a start-up phase puts
    the early look off instead of compiling in line.
    `WEAVEPY_FRAME_JIT_EARLY` sets the heat per instruction (`0` for
    none). Measured and left alone: tier 2's analyses cost these
    workloads 2 to 7 ms each on the main thread, three in four of them
    rejections, but analyzing a loop-free function later than its
    twenty-fourth call compiles its caller's loop first, which then
    never takes the direct call lane (146 instructions an iteration
    became 266).
  - Fix: a compiled function that caught an exception, kept it and
    returned left the kept traceback's frame with no locals
    (`e.__traceback__.tb_frame.f_locals` was empty). The compiled
    return checked whether anything else held the locals before it
    retired the activation, and retiring an activation a kept traceback
    still names is what hands the locals to its frame object, so the
    return then released them from under it. A return that retires such
    an activation now leaves the locals with the frame object and gives
    the reused slot fresh storage; `frame.clear()` on the traceback's
    frame still releases them.
  - Fix: `hasattr(obj, name)` or `getattr(obj, name, default)` in compiled
    code, whose `__getattr__` hook raised its `AttributeError` on the one
    call where the hook's activation had been handed to the core loop (a
    callee of the hook got its native code during the call), ran the
    finalizers of the hook's locals one statement late: the delivery that
    swallows the error for the probe didn't stop for the finalizers the
    dropped traceback queued. It does now, as a return's delivery does.
    The bug dates from the probe lanes and showed up as a rare failure of
    `test_getattr_hook_probes.py` under load, more often with early
    compiles. The test now switches the hook's constructor between two
    classes, which failed five runs in six before the fix.
  - Fix: `tracemalloc` lost the traces of warm code. An allocation made
    by a function evaluated without a frame, or by compiled code, got a
    traceback missing its innermost frames or no trace at all, in every
    tier (a function called 3,000 times showed it with both JITs off),
    and CPython's `test_tracemalloc` failed once functions compiled at a
    quarter of the old heat. Tracing now counts as an observer, as a
    trace function or a profiler does: starting it sends warm code back
    to framed evaluation and stopping it lets the fast paths resume.
    `test_tracemalloc_warm_code.py` checks the frames at 1 to 30,000
    calls, for code warmed before tracing starts, and for tracing
    started inside a hot loop.
  - Method calls through a descriptor written in Python. `obj.m(x)`,
    where the class resolves `m` to an instance with a Python `__get__`
    (a bound-method wrapper, a lazy or caching method descriptor), left
    compiled code at every call: the method load can't run code, so it
    declined and the interpreter finished the statement. The frame JIT's
    method load now calls `__get__` by the direct-call lane it uses for
    other dunders and leaves the result where the call expects its
    callee, guarded by the class's attribute version: 0.70 us a call
    from 2.0 with a callable-object result, 0.49 from 1.48 when
    `__get__` returns a function. An instance attribute still shadows a
    non-data descriptor, a `__get__` that raises unwinds from the call
    site, and finalizers run where the interpreter runs them
    (`test_descriptor_method_calls.py`).
  - `pickle` on files and on pickler objects. Only `dumps` and `loads`
    reached the native engine; `pickle.dump(obj, f)`, `pickle.load(f)`,
    `Pickler(f).dump(obj)` and `Unpickler(f).load()` ran the pure-Python
    engine at 40 to 70 times CPython's cost, and `shelve` with them.
    `dump` and `load` are now native entry points: `dump` encodes and
    makes one `write` call (0.98 us for a small dict, from 54; CPython
    1.34), and `load` finds the pickle's end by walking its frames and
    opcodes over the file's `read`, or straight over the buffer of an
    exact `io.BytesIO`, then decodes (1.30 us from 80; CPython 1.13). A
    `Pickler` or `Unpickler` object takes the native engine when it has
    nothing only the pure engine honors: an empty memo, no
    `persistent_id`, `reducer_override`, `persistent_load` or
    `find_class` of its own or from a subclass (the verdict is cached by
    class version, so a hook added later is seen), a plain-dict
    `dispatch_table`, protocol 4 or 5. It keeps the memo the encoder
    built in case a second `dump` follows (`Pickler(f).dump` 4.9 us from
    54, CPython 2.0; `Unpickler(f).load()` 3.3 from 77, CPython 1.3;
    `shelve` writes 5.0 and reads 3.3 against 2.1 and 1.0). Both
    constructors are a single Python frame (`Pickler()` 0.7 us against
    0.54, `Unpickler()` 1.0 against 0.26).
  - Fix: a set mutation queued by an element's `__eq__` (a `clear`, `add`
    or `discard` of a set that a lookup was reading at the time) waits
    for the set's next in-place change, and several fast paths made that
    change without applying it first: compiled `s.add(x)`, `s.discard(x)`
    and `s.remove(x)`, the interpreter's one-probe `add`, `s.pop()`,
    `s.remove(x)`, the three `_update` methods given an iterable, and
    `s |= x` and its siblings when they take the general path. The
    cleared elements then reappeared beside the new one. Each now applies
    the queue or leaves the call to the method that does. The bug
    predates this work and showed up once module bodies compiled early
    (`test_set_deferred_ops.py`, now with a compiled loop over each
    operation). A read (`len`, iteration, `==`) between the queued
    mutation and the next in-place change still sees the set as it was.
  - `pickle` protocols 0 to 3. The native engine wrote and read
    protocols 4 and 5 only. An older protocol, which `shelve` files,
    caches written with `protocol=2` for Python 2 readers and many
    on-disk formats still use, ran the pure-Python engine: `dumps` at 29
    to 125 times CPython's cost and `loads` at 60 to 165 times for
    protocols 1 to 3, 10 to 59 times for protocol 0. The encoder now
    writes every protocol in the C pickler's exact bytes: no frames and
    `BINPUT` memo slots below protocol 4, `GLOBAL` lines with the
    Python 2 names `fix_imports` asks for below protocol 3, `bytes`
    through `_codecs.encode` below protocol 3, and below protocol 2
    instances through `copyreg._reconstructor`, text integers and
    floats, and at protocol 0 escaped strings and one `APPEND` or
    `SETITEM` an item. The decoder reads those streams, with or without
    a `PROTO` header, when their memo slots are written in order, and
    leaves the rest to the pure engine: Python 2 `STRING` opcodes,
    `pickletools.optimize` output, `INST` and `OBJ`, extension codes,
    persistent IDs. The helpers such a stream names are guarded, so a
    replaced `copyreg._reconstructor` or `_codecs.encode` is called, and
    a `find_class` override sees every global. Against CPython
    (in parentheses), in microseconds: protocol 2 `dumps` of a small dict
    0.62 (0.91), of 100 ints 0.95 (1.68), of 20 instances 6.8 (12.6);
    `loads` 0.65 (0.62), 1.11 (1.28) and 8.4 (7.3). Protocol 0: `dumps`
    of the instances 20.7 (39.6), `loads` 14.4 (23.5). The widest gaps
    left are `loads` of slotted instances (11.3 against 6.9) and of
    `bytes` below protocol 3 (2.3 against 1.5).
    `test_pickle_old_protocols.py` holds digests of the C pickler's
    output for 30 values at each protocol, and the exception type the C
    unpickler raises at every truncation of five of them.
  - `pickle.load` from a file opened with `open(path, "rb")` walked an
    unframed pickle with one `read` call an opcode and one an argument
    (protocols 0 to 3: 114 us for an 836-byte pickle that `loads`
    decodes in 10; a framed one costs two reads). The walk now scans
    the file's read-ahead buffer for whole instructions and takes them
    in one step, as the C unpickler does with `peek`, and an
    `io.BytesIO` buffer is scanned the same way in one pass: 10.6 us
    from a file and 10.6 from a `BytesIO` (CPython 7.9 and 24). A pipe
    is read no further than the pickle's end.
  - Fix: a NaN pickled at a binary protocol carried WeavePy's identity
    tag in its payload (`G` then `7ffc00002a5c3d71`), where
    `struct.pack` and CPython write the canonical `7ff8000000000000`.
    The encoder strips the tag and the decoder gives a canonical NaN a
    fresh one, as `struct.unpack` does. Also matched to the C pickler:
    a list of exactly 1,001 or 2,001 items closes its last batch with
    `APPENDS`, not `APPEND`, and a dict of a multiple of 1,000 entries
    writes the empty batch the C loop writes (the streams loaded the
    same either way).
  - An attribute site that sees more receiver classes than its caches
    hold fell off a cliff. Each cache is keyed by one class (four for a
    polymorphic site), so the fifth class's read went down the whole
    miss chain, was resolved by the core loop's helper, and then pushed
    another class's entry out: about 1,900 instructions for a read in
    compiled code and 3,600 for a property, at every read. `ast.walk`
    reads `node._fields` off twenty node classes at one site; a visitor's
    `node.accept(self)` and a base class's `__init__` do the same with
    calls and stores. Such a site now takes a megamorphic lane first
    (`mega_read` and `method_mega` in `frame_jit.rs`): a table shared by
    every site maps a class version and an interned name to the
    instance's place for it (a dict position or a `__slots__` member),
    and anything else is answered from the class's own attribute cache
    (`inst_attr_mega`, `inst_method_mega`, `inst_property_mega`): a
    class value no access binds, a plain method the instance doesn't
    shadow, or a property whose pure leaf getter is evaluated in place.
    A site whose reads the lane mostly can't answer retires it. The
    class cache also learned exact tuples, `bytes`, big ints and sets as
    class values (`LeafAttrKind::ValueAt`, which holds the value's place
    on the MRO, not a reference), which the interpreter's read left to
    the full handler (5,950 instructions a read against CPython's 310).
    Against CPython 3.13 in the container, over 800,000 reads at one
    site: a class tuple over 8 and 20 classes went from 11.0 and 12.2
    times its time to 2.0 and 2.3; an instance attribute over 20 classes
    from 6.5 to 1.4; a method call over 8 and 20 classes from 2.5 and
    3.7 to 1.6 and 1.9; a property over 4, 8 and 20 classes from 2.7,
    10.3 and 11.8 to 1.8, 1.8 and 1.9; a `__slots__` member over 20
    classes from 3.3 to 1.4. `test_megamorphic_attribute_sites.py` covers
    each kind at twelve classes, and what changes under a warm site: a
    descriptor added or removed, an instance that shadows, a late
    `__getattr__`, `__getattribute__` or `__setattr__`, a deleted
    attribute, an unset slot, a replaced `__dict__` and a reassigned
    `__class__`.
  - `self.x = v` at a site that stores into instances of several classes
    (a base class's `__init__` or setter) cost 2.5 times CPython from the
    second class on, in both tiers: the site's one shortcut named another
    class, so each store validated the class and looked the name up
    three times. A store site now keeps a place per class version in its
    polymorphic entries (`store_poly_note`, `core_store_other`), and the
    shared table takes over past four classes: 0.86 and 0.97 of
    CPython's time over 4 and 20 classes, from 2.5 and 2.6, and the
    interpreter alone runs them in 51 ms where it took 87.
  - `getattr(obj, name)` over many classes and names (`ast.iter_fields`)
    kept its per-class answers in a 64-entry table that twenty classes'
    fields overflowed; it holds 512.
  - A megamorphic site's class values (a class tuple such as `_fields`)
    had no entry in the shared table, so each read went through the
    class's own attribute cache and its checks. The table now holds them
    too: a class version and a name map to the value's place on the MRO,
    and an instance that could shadow the name declines. A site in
    megamorphic mode also consults the table as soon as its first cache
    misses, ahead of the polymorphic entries it would miss anyway. The
    end of a `for` loop over a tuple that something else still holds (a
    class's `_fields`) is taken in the loop's helper, where it went
    through the general iterator step. A walk that reads `node._fields`
    and loops over it for twenty node classes went from 1,873 to 1,603
    instructions a node.
  - `isinstance(obj, (A, B))` on an instance of a Python class answered a
    hit in place but sent every miss to the full check, which walks the
    tuple again and reads `obj.__class__` for each entry: 3,460
    instructions against CPython's 1,020 (`isinstance(x, (bytes,
    bytearray))` in `array`, `isinstance(x, (int, float))` in `numbers`
    code). A miss is now final in place when the class can't answer
    otherwise (neither `__class__` nor `__getattribute__` overridden, and
    no `os.PathLike` among the classes): 1,050. A PEP 604 union
    (`isinstance(x, int | None)`) takes the same path over its members,
    where it went through the full check and a copy of them. Building
    `int | str` from plain classes skips the operator search and the
    `hash()` and `==` calls the general deduplication makes (a plain
    class compares by identity): 5,600 to 2,900 instructions.
  - Smaller stdlib gaps, in container instructions against CPython's (in
    parentheses): `bytearray[:] = memoryview(...)` iterated the view an
    item at a time, 114,000 for 512 bytes, and now copies its bytes,
    2,200 (1,800). `array.array("d", other_array)` and
    `array.array("d", some_bytes)` took the Python constructor, 18,200
    and 13,200; the native constructor that built from lists now takes
    bytes, a bytearray and an array of the same type code, 2,000 (1,720)
    and 1,800 (2,090). `codecs.encode(s, "utf-8")` and
    `codecs.decode(b, "utf-8")` went through the registry and a
    `(result, length)` pair, 9,040 and 9,450; for an exact `str` or
    `bytes` and a spelling of UTF-8, ASCII or Latin-1 they call the
    method, 2,020 (2,560) and 2,290 (3,670), with the same note on a
    failure. `struct`: the integer and float codes read and write their
    bytes directly rather than through the general per-code helper, and
    `Struct.unpack_from`, `pack_into` and `iter_unpack` and
    `struct.calcsize` have native halves like `pack` and `unpack`:
    `Struct.pack` 1,470 to 480 (980), `unpack` 1,430 to 1,110 (910),
    `unpack_from` 1,780 to 1,250 (950), `pack_into` 3,470 to 1,570
    (1,180), `calcsize` 980 to 400 (560).
  - Arrays in loops and adapters, in container instructions against
    CPython's (in parentheses). The frame JIT's `for` lane that builds
    an array's iterator never fired, since `array.__iter__` is a Python
    method and the lane was behind a test for a native one, so every
    loop ran `__iter__` and the iterator's `__init__`; the lane now runs
    first, and `iter(a)` and the interpreter's iterator building take it
    too. `enumerate(a)`, `zip(a, b)` and `next(it)` stepped the iterator
    through the general lazy-iterator path and ended it with a
    `StopIteration`; they read the item off the buffer, and a two-array
    `zip` checks each iterator once a pair. Over 16 items:
    `for x in a` 6,600 to 4,900 (2,800), `enumerate` 48,100 to 10,600
    (4,700), `zip` 72,600 to 14,600 (6,300), `iter(a)` and four
    `next()` calls 5,730 to 2,970 (1,510). `a[i]` and `len(a)` in
    compiled code read the buffer directly while the class keeps its
    native methods: four reads 2,870 to 960 (1,280), two `len()` calls
    1,030 to 570 (500). A stepped slice, `a[::2]`, built a list of
    one-item byte strings in Python, 25,600; it copies the items
    natively, 2,470 (1,280). The iterator's type is named
    `arrayiterator`, as CPython's is, and an index too large for a
    machine word raises CPython's message. `struct` formats of up to
    four plain items (`<HH`) build their tuple without a vector.
  - `for k, g in itertools.groupby(xs)` in compiled code took each
    group through the general lazy-iterator step, built the
    `(key, group)` tuple, then unpacked it; the loop's pair step now
    takes the key and the group directly: 10,200 to 8,500 instructions
    for four groups over nine characters (5,000).
  - `enumerate` and `zip` over the iterators of a `deque`, an
    `OrderedDict` and its views, an `xml.etree` element, or a dict whose
    first step was already checked took every item through the general lazy-iterator step,
    which ended in a raised `StopIteration`. They now take each source's
    item where the step runs no code (a deque's, `OrderedDict`'s or
    element's iterator, a dict's over an unchanged dict, an array's);
    where a
    `zip`'s second source has ended, the first one's item is held for
    the general step, which finishes as before. `iter()` of a deque, an
    `OrderedDict` or its view, or an element builds the native iterator
    without a method lookup or a bound method. Over 16 items, against CPython's
    (in parentheses): `enumerate` over a deque 43,200 to 16,400
    (4,500), over a `Counter` 36,300 to 10,800 (4,700), over an
    `OrderedDict` 38,400 to 12,900 (7,200); `zip` with a list over a
    deque 56,000 to 20,000 (5,600), over a dict's keys 20,800 to 14,000
    (5,900), over an `OrderedDict` 59,700 to 18,900 (8,300); `iter()`
    and two `next()` calls on a deque 5,290 to 2,590 (1,060), on an
    `OrderedDict` 4,610 to 2,060 (1,400). Over an element's 16
    children: `enumerate` 47,100 to 17,400 (5,900), `zip` 59,800 to
    21,200 (7,100), `iter()` and two `next()` calls 4,290 to 2,920
    (1,050).
  - Fixed: `enumerate()` over a dict, a dict view or a set kept going
    after the source changed size, where CPython raises `RuntimeError`;
    its checked step now runs its source's.
  - A `bytearray`'s iterator steps in place in `next()` and `zip`, as
    a list's does, and a comprehension over a `bytearray` or a plain
    `memoryview` builds its iterator in compiled code rather than
    leaving it on every pass: over 16 bytes, `iter()` and two `next()`
    calls 3,570 to 1,970 instructions (CPython 980), `zip` with a list
    18,300 to 12,100 (5,420), `[x for x in b]` 7,410 to 5,990 (3,450),
    over a `memoryview` 6,230 to 4,840 (4,340). `d |= other` of two
    dicts merges in compiled code; it left compiled code on every
    `ChainMap.__iter__`. `dict.fromkeys(d)` copies the source's table,
    hashes and all, as CPython does, rather than inserting each key
    again, and `set().union(d, ...)` adds a dict's keys with their
    stored hashes. Iterating a `ChainMap` of 16 keys went from 28,400 to
    14,900 (11,000), `iter()` and two `next()` calls from 25,500 to
    12,000 (9,500), and `list()` from 49,700 to 31,600 (15,500).
  - `list(elem)` and `sorted(elem)` of an `xml.etree` element copy its
    children list, as they copy a deque's items, rather than stepping
    its iterator child by child: over 16 children 14,000 to 2,270
    (3,300), and `sorted(elem, key=id)` 19,100 to 7,150 (9,160).
  - The deque iterator's in-place step remembered one class found not
    to step natively; a `DictReader` and the `csv.reader` it steps took
    turns and looked `__next__` up on every row (`csv_ops` +2%
    instructions after the step went into `next()` and the
    interpreter's loops). It now remembers four.
  - A class without `__slots__` of its own under one with members (an
    `OrderedDict` view under `MappingView`, a user's subclass of a
    slotted class) kept the members it inherits by name, so compiled
    code found no place for them and every read took the slow lanes and
    a class lookup: 1,410 instructions for `o.x` (CPython 158). Such a
    class now lays out its inherited members beside its instances'
    `__dict__`, and the read is 58, as for a slotted class; `len()` of an
    `OrderedDict` view went from 2,890 to 1,440 (260). Its constructor
    plan still takes its `__init__`'s stores as dict stores.
  - Fixed: `dict(zip(it, ...))` with an instance iterator (a deque's
    iterator, a class with `__next__`) raised its `StopIteration` rather
    than ending.
  - A second adapter sweep (`sum`, `max`, `set`, `tuple`, `dict(zip())`,
    `in`, `map`, `filter`, `any` and `len` over the same containers)
    found membership and set building taking the iterator protocol.
    `x in mv` for a byte memoryview now searches its buffer (0.08 of
    CPython's instructions, from 3.06), as does `set()` of a `bytes`,
    `bytearray` or memoryview (2.86 to 1.72); `tuple(mv)` is 0.79 (from
    2.17). `x in elem` for an `xml.etree` element whose children keep
    `object`'s `__eq__` compares identities (4.39 to 0.87), and
    `set(d.keys())` copies the stored hashes as `set(d)` does (2.89 to
    0.98).
  - `deque(maxlen=n)` with no iterable missed the native constructor,
    which took keywords only in parameter order, and ran `__init__`:
    3.6x CPython's instructions, 1.04x now. Fixed: a deque made with
    `maxlen=True` wasn't bounded (the native methods read only an int);
    it's bounded at 1, as CPython's is.
  - Interpreted descriptor and dunder shapes, swept with both JITs off
    (`b.p`, `b == 3`, `b < c`, `b[1]`, `b.sm(1)` and others on a plain
    class), read 1.4x to 3.3x CPython's instructions. The quiet loop
    evaluated a pure leaf getter, comparison method or `__getitem__`
    without an activation, but only after handing the instruction off
    through four or five layers, and `==` probed numeric, sequence and
    union payloads before calling the class's `__eq__`. The loop now
    evaluates them in place, and a getter that returns one of `self`'s
    fields is read at the attribute site's cached place: a property read
    went from 1,035 to 534 instructions (CPython 469), `b == 3` from
    2,591 to 914 (862), `b < c` from 2,088 to 925 (892), `b[1]` from
    1,101 to 746 (452), and a property with an expression body from
    1,379 to 1,060 (581).
  - The quiet loop read its code's method-site table once per reload.
    A loop that started before the table existed (the code warmed up in
    it) never saw the slots allocated meanwhile, so a static or class
    method read through an instance was resolved again on every call:
    `b.sm(1)` went from 1,547 to 1,287 instructions, `b.cm(1)` from
    1,566 to 1,306. An empty view is now read again until the table is
    there, for stamp sites too.
  - Every inlined comprehension (PEP 709) left the quiet loop at its
    `LOAD_FAST_AND_CLEAR`, which saves the shadowed local. The loop now
    runs it in place: an interpreted `sum([x for x in t])` went from
    2,605 to 2,361 instructions.
  - A method call at a site that sees more receiver classes than its
    caches hold (`o.m()` over 20 classes) resolved the method through the
    class's attribute cache on every call in compiled code, after the
    slow helper's other checks, and the interpreter's site turned over
    its three earlier entries each time. A shared table now keeps each
    class version's function for the name (the instance must still not
    shadow it), checked first, and a site whose entries keep turning
    over stops replacing them: compiled, 926 instructions to 750 (CPython
    626); interpreted, 1,331 to 1,235.
  - `f(*lst)` of a pure leaf over a list built a tuple and took the
    general path (1,610 instructions, 1.9x CPython); it now evaluates in
    place over counted copies of the items, as a tuple does (861). A
    function that takes only `*args`, called over a tuple, gets the tuple
    itself, as CPython passes it, rather than its items spread and packed
    again: `star(*t)` went from 1,193 to 977 (795).
  - `s in ('a', 'b')` and `n in (1, 2, 3)` compared each item through
    the general member test, and tier 2's helper took the full
    containment path, about 300 instructions an item: compiled, a `str`
    missing a four-item tuple read 1,390 instructions against CPython's
    626. A `str` or machine `int` needle now scans scalar items directly
    (other items still go to the general test), in the interpreter and
    in tier 2's helper, for lists there too: 213, and an `int` hit 992 to
    196. glob's hidden-name test (`path[0] in ('.', b'.'[0])`) is this
    shape.
  - `isinstance(x, str)` and `isinstance(x, (bytes, bytearray))` of a
    builtin value checked each class for an `__instancecheck__` through
    its metaclass and walked the ABC cache's lanes. A value of a common
    builtin kind against classes under `type`'s own check now answers
    from its class's MRO in order: the two checks went from 1,537 to
    1,376 instructions compiled (CPython 1,230) and 2,103 to 1,941
    interpreted.
  - A new empty set or dict (`set()`, `{}`) scanned its (absent) items
    before its deferred tracking, as an empty list no longer did:
    `s = set(); s.add(1); 1 in s` went from 1,333 to 1,269 instructions.
  - `setattr(C, "x", i)` reached `Interpreter::call`'s chain of builtin
    names, copied the name into a new string and probed the class's dict
    three times for one store (same object, inert value, insert). It's
    now an early arm that reads an exact `str` name in place, and the
    store probes once: 2,328 to 1,491 instructions (CPython 794).
    `delattr` takes the same arm. An enum's member creation pays this per
    member, but it's mostly interpreted warm-up: a 40-member class still
    costs 2.6 times CPython's.
  - `isinstance(x, K)` and `issubclass(c, K)` with a metaclass hook
    looked the hook up on the metaclass and inspected it as a possible
    `abc` forwarder on every call, and the compiled call site asked the
    in-place `isinstance` lane twice before declining. The hook is now
    found once per metaclass version, only `ABCMeta`'s own is inspected
    (a negative verdict is remembered too), and a declined lane isn't
    asked again: 3,952 to 2,767 instructions (CPython 1,155), and
    `issubclass` 1,898 to 1,644 (1,200).
  - `i in [E()]` of an item with a Python `__eq__` asked the native
    membership test three times in compiled code and then left it for
    the interpreter. A list or tuple the native tests leave now takes
    the full test in place, with the frame synced as a dunder call syncs
    it: 2,258 to 1,355 instructions (CPython 784).
  - A thread's first string hash zeroed a fresh 24 KB hash memo, and its
    exit ran `_threading_local._clear_thread` even when it had never
    touched a `local`. Exited threads' memos now go to a small pool for
    the next threads, and `_threading_local` keeps the idents that have
    a namespace, which the exit checks first: starting and joining a
    thread went from 303,000 to 270,000 instructions (CPython 60,000;
    the rest is interpreted `threading.py` and about 400 allocations).
  - `typing.get_type_hints(f)` ran at 1.43 times CPython 3.14's
    instructions, and its pieces showed attribute cliffs: a function's
    `__type_params__`, `__dict__` and `__closure__` (computed, not
    stored) missed every in-place read and took the slow attribute
    helper's lanes, 1,770 to 2,072 instructions against CPython's 450,
    and `getattr(f, "__type_params__", ())` cost 3,617 (653). The
    in-place function read now answers every computed field the full
    read does without running code, `getattr()` and `hasattr()` take it
    too, and each now costs 640 to 920. A union's `__origin__` (2,372)
    is answered where the compiled miss reads the namespace's entries
    (690), and `hasattr(u, "__origin__")` 2,099 to 843.
  - `int | None == typing.Optional[int]` cost 4,260 instructions (CPython
    506), and `hash()` of one 3,875 (631): the comparison walked the
    whole rich-comparison protocol, and the hash built a frozenset of
    the members after hashing each. A union of plain classes (members
    whose metaclass is `type`) now compares as an identity set in the
    native comparison and hashes from its members' identity hashes, with
    its namespace probed by pre-hashed keys: 1,217 and 1,403.
  - Two divergences found on the way: a function's `__dict__` entry
    named `__closure__` (or `__code__`, `__globals__`, `__builtins__`,
    `__dict__`) shadowed the field, where CPython's data descriptor
    wins; and a union's hash ignored a metaclass `__hash__` on its
    members (`hash(A | int) != hash(B | int)` though `A == B` and both
    hash to 7). Both now match CPython. Sets and frozensets of such
    classes still ignore the metaclass's `__hash__` and `__eq__`
    (`len({A, B})` is 2, CPython's 1).
  - `inspect.getmembers(G)` of a `typing.Generic` subclass ran at 1.30
    times CPython's instructions, and `getattr(G, name)` over its 33
    names at 4.2 times: the in-place class read declined every dunder no
    dictionary on the MRO holds (`object.__repr__`, `__dir__`, served as
    slot wrappers by the full path), every class method
    (`__init_subclass__`, `__class_getitem__`, `__subclasshook__`), and
    `__doc__`, `__dict__`, `__class__` and `__module__`, each 2,000 to
    4,900 instructions against CPython's 530 to 790. It now answers each
    as the full path would, keeping slot wrappers and class methods (to
    bind at each read) in its memo by class version: single reads cost
    560 to 960, the 33-name loop 73,000 to 31,500 (CPython 14,450), and
    `getmembers` 1.13 times CPython.
  - A builtin method read without a call through an instance of a Python
    subclass of a builtin (`m = self._queue.append`) binds the method
    the class's version cached at the compiled site rather than taking
    the slow helper, and filling a method cache that already holds the
    same entry is skipped: `threading.Event` set/wait/clear 13,849 to
    12,532 instructions, `with cond:` 3,163 to 2,723, and an exit stack's
    callback push 2,908 to 2,468.
  - A loop over `zip(a, b, strict=True)` ended through the general
    path, which steps each source once more to check the lengths: 5,391
    instructions a short loop against CPython's 3,742. When every source
    is a plain sequence iterator at its end, the loop's quiet end now
    exhausts them all and stops in place, and unequal lengths still
    raise from the full path (3,737).
  - Builtin method calls on exact `str`, `list`, `dict` and `set` values
    inside a generator body (`" ".join(w.upper() for w in words)`) took
    the general call, since a native method that raised there had no
    way back to the interpreter. The compiled generator now calls them
    in place as other functions do, and one that raises reruns through
    the full call, which raises at the same item having changed
    nothing: 12,819 instructions to 11,215 (1.44 to 1.26 times CPython).
  - Building a container from a short `map`, `zip` or generator ran at
    1.3 to 1.9 times CPython's instructions while each item cost the
    same as CPython's or less: the gap was a fixed 1,200 to 2,300 a call,
    spread over about ten layers between the compiled call and the
    drain, each checking for kinds it doesn't serve. `list(map(len,
    words))` of a leaf builtin over a list's cursor now drains ahead of
    the other adapters' checks and ends at the cursor's end (one item
    3,910 to 3,445); a non-strict `zip` of list and tuple cursors whose
    end runs no code is collected by the pure constructor that's tried
    first (`list(zip(a, b))` 4,519 to 4,080, `list(zip(*m))` 5,201 to
    4,764); a generator is drained ahead of the checks for arrays,
    deques and length hints, and a container's call no longer tries the
    pure constructors with one (`list(g)` of one item 4,228 to 3,750,
    `set(g)` 4,587 to 4,081, `dict(g)` 5,127 to 4,571, whose keys skip
    the hashability check when they're of a kind that always hashes).
  - `sep.join(map(f, xs))` joins in place, without leaving compiled
    code, when `f` is a leaf builtin answering a `str` or `str` itself
    and every item is an immutable scalar (until now only a dict's
    `__getitem__` did): `",".join(map(str, ints))` 6,075 to 3,452
    instructions over four items (CPython 4,509), 20,220 to 12,825 over
    32 (23,718).
  - Small functions compiled as leaf plans read a tuple's or list's item
    by an int (`lambda kv: -kv[1]` as a sort key) without the general
    subscript: `sorted(d.items(), key=lambda kv: -kv[1])` 8,370 to 8,064.
  - A slice of a list that a global holds (`XS[::-1]`) copies the list's
    items without first copying the list (1,367 to 1,166; CPython 1,008);
    set algebra probes the other set natively for keys that compare
    natively; `dict()` of a generator of two-item lists (`p.split("=")`)
    reads each pair directly (a `k=v;...` parse 12,017 to 10,983).
  - A failed file syscall (`ENOENT`, `ENOTDIR`, `EISDIR`, `EEXIST`,
    `EACCES`, `EPERM`) builds its `OSError` with every field in one step,
    and keeps the OS message per thread until `locale.setlocale` changes
    the locale, where it used to format and translate the message and a
    `[Errno N] ...` text that nothing read, then store five fields one at
    a time. On the Mac, counting the system call's kernel work, a missing
    path's `os.stat` went from 18,855 instructions to 10,868 (CPython
    14,082), `os.path.exists` of one from 19,416 to 11,534 (15,050) and a
    missing `open()` from 21,063 to 13,518 (19,217).
  - `os.stat` on Unix fills the `stat_result` straight from the
    metadata, its instance dict a copy of a keyed template with the
    values put in, instead of collecting named fields and hashing 16 keys
    per call: `os.path.exists` of a file 20,613 to 18,432 on the Mac
    (CPython 19,790), 6,605 to 5,382 in user code on Linux (5,342). On
    macOS it now reports the real `st_flags`, `st_gen` and
    `st_birthtime` rather than 0, 0 and the change time.
  - Closing a file dropped its unread read-ahead by handing it out first,
    which moved every unread byte to the buffer's start only to free it;
    it now just drops the buffer. (Callgrind counts the move byte by
    byte, so `with open(p, "rb") as f: f.read(16)` on a 12 KB file reads
    33,150 to 9,020 there, while the Mac's count, where the move is one
    instruction, is unchanged.)
  - A text file's lines skip their decoding, `\r` scan and later
    character count when they're ASCII without a `\r`: the read-ahead
    marks how far its bytes are known to be so, scanning them a word at a
    time once, and such a line becomes a `str` born with its length.
    `for line in f` over 200 lines of 18 bytes went from 183,724
    instructions to 150,454 in user code on Linux (CPython 131,071), and
    over a `StringIO`'s lines, checked a line at a time, from 50,627 to
    39,825 for 50 lines (33,845).
  - A text file's `read()` of the whole file zeroed a fresh 64 KB block
    per call before reading into it, and `read(n)` zeroed `n` bytes;
    both now read into a vector's spare room (`with open(p) as f:
    f.read()` of 2.3 KB 84,464 to 19,604 under callgrind, which counts
    the zeroing byte by byte; CPython 36,568).
  - `zlib` compression and decompression zeroed a 16 KB output block per
    call (flate2's zlib-rs backend zero-fills even the buffers its
    `*_uninit` calls take), so the first block is now sized to the input:
    zlib's compressed-size bound to compress, four times the input (at
    least 256 bytes) to decompress, with 16 KB blocks after that. A
    round trip of 240 bytes went from 331,090 instructions under callgrind
    to 281,751 (CPython 102,656); the rest is zlib-rs clearing its 128 KB
    hash table on every reset, as zlib-ng does.
  - `json.dump` with no `default` hook encodes the whole value in one
    piece and writes it once, instead of a `write` call per chunk; a value
    that fails to encode is encoded again in chunks, so the file holds
    what CPython's chunked writes leave before the same exception.
    Dumping a small dict to a file went from 235,694 instructions to
    17,864 (CPython 113,520), to a `StringIO` from 226,912 to 22,757
    (CPython 83,695).
  - `io.TextIOWrapper` checks its encoding against the codec registry's
    memo of earlier lookups in place, as CPython's C lookup reads its
    cache, rather than calling `codecs.lookup` through Python. Its state
    reads and stores use each field name's remembered hash, replace an
    existing value in place, and size the dict once; `write` borrows its
    text and common codec names skip normalization. Wrapping a `BytesIO`,
    writing and flushing went from 39,241 instructions to 31,831 (CPython
    20,466); `open` with an explicit encoding shares the faster check.
  - A class method called through an instance or a class (`self.cm(x)`,
    `cls.cm(x)`) was lowered as a fused method call, whose guards take
    only a receiver bound as `self`: they failed on every call, which
    then loaded the method on the slow path and ran it as a separate
    frame. The fused call now takes only functions the method load
    resolved as plain methods, so a class method's call runs its body in
    line behind the ordinary load, and the frame JIT's method load reads
    the site's static- and class-method memo before its other lanes. A
    loop calling `self.cm(i)` went from 629 instructions an iteration to
    345, `cls.cm(i)` from 506 to 323, and `self.sm(i)` from 340 to 279
    (a plain method call stays at 101; CPython 921, 930, 660 and 509).
  - `hashlib` objects store their attributes the way a plain instance's
    `__init__` does, in the split layout over the class's shared names
    (all at once for a fresh object), instead of a dict built key by key.
    Method loads on a new hasher now hit their caches rather than taking
    the slow path every time, the handle is read by its remembered hash,
    and `copy()` has a leaf half. `bytes.ljust` reserves once instead of
    growing a byte at a time, and the padding methods return an exact
    `bytes` receiver itself when no fill is needed, as CPython does. On
    the Mac, `hmac.new(key, msg, hashlib.sha256).hexdigest()` went from
    46,148 instructions to 37,769 (CPython 37,120), `hashlib.sha256()`
    from 3,828 to 3,041 (3,275), `h.copy()` from 4,916 to 2,797 (2,861)
    and `b"key".ljust(64, b"\0")` from 2,028 to 911 (912).
  - `SimpleNamespace` equality compares the two namespaces' dicts
    natively, with each value's own `__eq__` (it used to ignore them).
    `a == a` went from 3,191 instructions to 605 and two equal
    namespaces from 3,715 to 803 (CPython 780 and 903).
  - `list()`, `tuple()` and `sorted()` of a `csv.reader` collect its
    rows with the reader's native step, record by record, and hand the
    rest to the iterator protocol only where that step can't go on (a
    record that raises, a source it can't read). On the Mac,
    `list(csv.reader(["a,b,c", "1,2,3"]))` went from 15,743
    instructions to 8,158 (CPython 5,875).
  - `int.from_bytes` over a list or tuple of ints reads them as the
    bytes in place, and a compiled call over a `map` or generator calls
    the class method's full body directly when its leaf half declines,
    instead of leaving compiled code. `int.from_bytes([192, 168, 1, 1],
    "big")` went from 7,263 instructions to 1,208 (CPython 2,844), over
    `map(int, parts)` from 9,901 to 6,051 (5,268), and
    `ipaddress.ip_address("192.168.1.1")` from 30,212 to 21,561
    (19,895).
  - A class's `__base__`, `__flags__`, `__annotations__`, `__mro__` and
    `__bases__` are answered in place, read plainly or through
    `getattr`, rather than through `type`'s full lookup, and a site
    remembers them for the class's version (reading the links tuple and
    the annotations off the class at each hit, so a remembered
    `__mro__` can't keep a dead class alive). `type`'s `__mro__` and
    `__bases__` getsets return the class's one tuple, so `C.__mro__ is
    getattr(C, "__mro__")` holds under a metaclass, as it does in
    CPython, and `getattr(int, "__module__", None)` reads the builtin's
    module without a miss. On the Mac, `int.__base__` went from 2,726
    instructions to 167, `cls.__flags__` from 4,475 to 145,
    `cls.__annotations__` from 3,384 to 771, `cls.__bases__` from 1,116
    to 297, `cls.__mro__` from 852 to 274 and `getattr(int,
    "__module__", None)` from 4,503 to 584 (CPython 462, 628, 782,
    458, 382 and 763).
  - `unicodedata.normalize`'s composition looks pairs up in an
    Fx-hashed table (SipHash cost more than the rest of a short
    string's composition) and skips the table for a second code point
    below U+0300, which no composition takes. On the Mac,
    `normalize("NFC", "cafe\u0301")` went from 3,262 instructions to
    2,352 (CPython 3,130).
  - `binascii.hexlify` with a separator, or a separator and a group
    size, takes the call's native lane instead of the keyword path:
    `hexlify(b"abcdef", "-")` went from 1,685 instructions to 1,390 on
    the Mac (CPython 1,121). Its separator rules now match CPython's: a
    one-character `str` up to U+00FF is that byte, a longer or empty
    separator is "length 1" whatever its type, and a group size of zero
    leaves the separator out instead of raising.
  - Code that tier 2 compiled loop regions for but whose call entry it
    missed, and whose loops never run (`asyncio`'s `_cancel_all_tasks`
    with no task to cancel, the selector loop's `close`), stayed
    interpreted for good: the frame JIT left it to tier 2, which never
    retries a call entry. The frame JIT now takes such code after its
    usual wait for cold code whose call entry missed. `asyncio.run` of a
    coroutine that returns at once went from about 543,000 instructions
    a run to 528,000 late in a long loop (CPython 309,000); the rest of
    its distance is about 3,500 interpreted bytecodes a run in code
    called once per run.
  - Loops over more of the iterators the native steps know end in place
    instead of leaving compiled code at the end: a `ChainMap`'s keys, a
    `bytearray`, a set, a reversed dict, a dict view, and `chain`, `map`,
    `filter`, `compress`, `takewhile`, `pairwise`, `product`,
    `permutations`, `combinations` and `zip_longest` adapters inside a
    generator expression that `sum()`, `any()` or a comprehension steps.
    An iterator something else still holds stays exhausted, and one whose
    dict or set changed size still raises. `enumerate()` steps a set, a
    reversed dict and a text file or `StringIO` (by its line reader) in
    place too. Per iteration of a loop over a fresh 8-item source on the
    Mac: `enumerate` of a set went from 23,558 instructions to 4,711
    (CPython 4,387), of a reversed dict from 26,008 to 5,404 (4,942), of
    a `StringIO` from 21,686 to 11,919 (8,923), of `d.items()` from
    13,033 to 10,400 (5,886) and of a `bytearray` from 9,702 to 7,103
    (3,968); a comprehension over a reversed dict from 20,514 to 5,385
    (4,042), over a `bytearray` from 6,809 to 3,628 (3,079) and over a
    `ChainMap` from 16,898 to 14,871 (10,686); `sum()` over a `chain`
    from 14,757 to 10,988 (12,093) and `any()` over a `map` from 13,867
    to 9,292 (7,786). The battery's `os_listdir_walk` and
    `file_read_binary_chunks` run 23% and 24% fewer instructions.
  - `binascii.hexlify` with a separator writes the digits and separators
    in one pass over the bytes' own buffer, instead of copying the input,
    encoding it and copying again around the separators:
    `hexlify(b"abcdef", "-")` went from 1,390 instructions to 1,281
    (CPython 1,121).
  - A `for` loop over `map` or `filter` whose callback is a Python
    function that calls or stores (no pure leaf) steps a list's, tuple's
    or range's next item and calls the callback straight from the core
    loop's lane, instead of trying the steps that run no code and then
    going through the general adapter step's six layers. The steps that
    run no code turn such a callback away with one load of its recorded
    verdict, before the larger function that peeks the item. Per loop
    over 10 items on the Mac: `map` went from 31,289 instructions to
    26,156 (CPython 8,553), `filter` from 31,612 to 26,002 (8,843), and a
    `map` with a pure-leaf callback from 9,842 to 9,468 (8,393). A
    native caller's direct entry into tier 2 also skips the tier-2
    state's lookup for every function tier 2 hasn't compiled with an
    entry to take (a code bit tier 2 sets when it installs one), about
    100 instructions a call. The rest of such a call is about 1,000
    instructions of lean-frame layers spread evenly, with no line over
    20.
  - `str.format_map(d)` from compiled code takes its native lane when the
    fields the template names hold plain values, whatever else the dict
    holds (it used to need every value plain, so a list beside the
    fields sent the call down the general path): `"{a}-{c}".format_map(d)`
    went from 4,688 instructions to 2,743 on the Mac (CPython 3,185).
  - The hash constructors, `zlib`'s functions, `sys.audit`, `json`'s
    encoder constructor, `weakref`'s dead-entry callback and `warnings`'
    lock functions run their bodies directly from compiled code. They
    were listed for the interpreter's dispatch only to keep them off the
    native-call caches, and no branch of that dispatch takes them, so
    each call compared its name against the dispatch's chain of names
    for nothing. A module attribute store from compiled code finds the
    name by its cached hash instead of hashing it again. On the Mac,
    `hashlib.md5(b"hello").hexdigest()` went from 6,087 instructions to
    2,083 (CPython 7,477) and `with warnings.catch_warnings(): pass` from
    18,709 to 18,364 (13,595).
  - `list(struct.iter_unpack(fmt, b))` checks the iterator class's own
    `__iter__` and `__next__` once per class version, as the loop step
    already did (5,039 instructions to 4,741 on the Mac, CPython 2,915);
    a constant slice of ASCII text in a compiled callback (`h[8:12]` in
    `UUID.__str__`) is cut in place (`str(uuid)` 8,826 to 8,257, CPython
    7,362); and `bytes.translate(None, delete=...)` keeps its deletion set
    as a bitset, the last one built reused while the caller passes the
    same bytes, as `shlex.quote` does (`shlex.join` 14,187 to 13,872,
    CPython 13,361).
  - Tier 2 kept a statement call's discarded result alive. Each object
    result took a pin in the activation's table until 512 of them filled
    it and the loop left to clear them, so `for i in range(n): P(i, 2)`
    freed its instances in batches, after the instance pool had filled,
    and every construction allocated afresh. A `POP_TOP` right after a
    Python call now gives the pin back when that call pushed it fresh and
    the instance dies plainly (only atomic values, no weak reference, no
    `__del__`), so the instance goes back to the pool at once: `P(i, 2)`
    went from 1,771 instructions to 1,609 on the Mac (CPython 1,369).
  - An `__init__` whose body is only `pass` is a store-only `__init__`
    with no stores, built without a frame (1,697 instructions to 1,147
    with `__slots__ = ()`, CPython 1,071; 1,698 to 1,157 without, CPython
    1,176). The frame JIT's lane for store-only constructors reads the
    class's plan before its global checks, which `ctor_direct` makes
    again for every other class: `C()` of a class with no `__init__` went
    from 1,216 to 1,108 (997).
  - The store-only and leaf `__init__` shortcuts released the arguments
    their `__init__` ignores first to last, and the leaf shortcut left a
    dying argument's finalizer queued past the call. They now release
    them last first, as the `__init__` frame's locals go; the leaf
    shortcut runs queued finalizers at once; and the store-only shortcut
    leaves a call whose ignored argument would die to the general call.
    `test_frame_release_order` covers both. The general constructor path
    also runs such a finalizer late (`x = C(D("a"), D("b"))` with `b`
    ignored logs `b`'s death after the caller's next statement), in every
    tier; that's left for a separate fix.
  - Looked at and left: an `__init__` that computes what it stores
    (`self.a = a + 1; self.b = [b]`) runs in the leaf-plan interpreter at
    1.7 times CPython's instructions. Its plan's native code, with stores
    buffered as effect leaves do, measured slower, as the comment there
    says.
  - An instance that holds a list or a dict (`self.items = []`) wasn't
    pooled: the instance pool took only instances whose values are all
    atomic, so `for i in range(n): Lst(i)` allocated each one afresh. An
    instance still in the collector's young set, of a plain Python class
    with no `__del__`, now goes back to the pool too, leaving the young
    set and the weak reference and handle tables as a dying one does, and
    tier 2 gives back the pin of such a discarded call result at once
    (2,047 instructions to 1,946 in the Linux container, CPython 1,430).
    One whose `__dict__` was read stays out: its next tenant would start
    with a published dict, which every attribute store goes through
    (`logging_ops` read 10% more instructions with it pooled, from
    `Formatter.format`'s `record.__dict__`).
    `test_pooled_container_holders` checks that no state carries over,
    that the held values die with the holder, that a kept `__dict__`
    keeps its values and that cycles are still collected.
  - `sep.join(g)` over a fresh generator whose steps run no Python code
    drains it in place, as `list(g)` already did, instead of going
    through the full call path, which registered the caller's frame and
    left compiled code at its return: `''.join(gen(s))` went from 6,884
    instructions to 3,975 on the Mac (CPython 3,007). A generator that
    can't be drained that way (one that calls, or has started) keeps the
    old path, with the items already taken put back in front of it. A
    non-`str` item raises CPython's `TypeError`.
    `test_str_join_generator_drain` covers it.
  - Reading a method off a `bytearray`, `bytes` or `tuple` as a value
    (`append = res.extend`, as `urllib.parse.unquote` does) takes compiled
    code's builtin method lane, as lists, dicts and strings already did:
    4,337 instructions to 2,341 (CPython 2,660). With the join above,
    `unquote("a%20b")` went from 27,516 to 25,070 (21,700).
  - The check for pending weak reference callbacks at the end of a
    constructor returns at once when no finalizer of any kind is pending,
    instead of reaching its thread-local queue (about 40 instructions per
    construction).
  - Looked at and left: an `__init__` that computes its values still
    costs 1.5 to 1.6 times CPython's instructions, spread over the frame
    JIT's constructor layers and the leaf-plan interpreter; tier 2 hands
    loops that dense in calls back to the frame JIT on purpose.
    `difflib`'s `find_longest_match` and `parse_qs` are spread over
    dictionary and keyword-call helpers.
  - Looked at and left: JIT compiling is 4.4% of the instructions across
    ten profiled battery cases (up to 10% in `difflib` and
    `threading_queue`), most of it code generation, at about 2,100
    instructions per IR instruction. Charged to the backend's own source
    lines through each instruction's inline stack
    (`target/cgx/inl.py`), the profile is flat: no line reaches 2%.
  - A property that caches through `try: return self._x` and
    `except AttributeError:`, read on a fresh instance (`pathlib`'s
    `_tail` and `__str__`), cost 9,878 instructions for a plain instance
    on the Mac (CPython 6,730) and 9,905 for a slotted one (6,840). Each miss ran about a dozen lanes of the slow attribute
    path and the full lookup before raising, and formatted the message
    anew. A site that missed a name for certain now keeps the class
    version it missed under: the next miss under that version checks
    only the instance (its own dict, or the unset slot the site knows)
    and raises. The site also keeps its last message, reused while it
    reads the same (for a plain class, while the class version stands):
    8,026 and 8,260 instructions, and `str(p)` through two such caches
    16,039 to 15,083 (12,900). `test_repeated_attribute_misses` covers
    class changes, a property or `__getattr__` added later, an instance
    that gains the name, and renames.
  - Fixed on the way: a class renamed by `C.__name__ = "New"` was named
    by its old name in a missing attribute's message (CPython names the
    new one).
  - Fixed: `tracemalloc` checks whether a traced object is still alive
    through a weak reference, which keeps a dead `bytes` object's whole
    allocation, and it dropped the dead objects' traces only when queried
    or every 65,536 traces. A loop that built and discarded a 200 KB
    `bytes` under tracing held all of them (3,000 calls 706 MB,
    `test_tracemalloc_warm_code`'s 30,000 calls 6 GB, which ran the
    Linux container out of memory), and the traced peak counted them
    all. Traces are now also swept once the bytes traced since the last
    sweep pass 16 MB, or the total that sweep left when that's larger,
    and before the peak is read: 51 MB, with a peak of 16 MB where
    CPython's is 195 KB. `test_tracemalloc_dead_traces` covers it.
  - Looked at and left: the caught `AttributeError` still costs a frame
    registration (the getter's frame joins the core loop so the handler
    can run, about 780 instructions), the exception's construction and
    traceback (about 900), and the handler's exception operations.
  - The Windows bench gate failed twice on `dict_ops` (1.16 times the
    merge base; Linux read 1.03 to 1.12) with instructions only 1.5%
    over the merge base's. A cache simulation (`--cache-sim=yes`) showed
    28% more instruction-cache misses. A method call site's cache of a
    list's, dict's, set's or str's method was filled only when the
    frame JIT compiled the code, from the interpreter's cache for the
    site. The fixture's function compiles during its first loop, before
    its second loop's `d.get(...)` has run, so that site never cached the
    method and every call took the slow load with its cold code. The
    slow load now fills the site's cache: 456.6M to 439.9M instructions
    in the container (merge base 449.9M), cache misses 1.89M to 0.47M,
    and the fixture's time level with the merge base's (40.1 against
    40.8 ms; it read 44.9). `test_builtin_method_sites_first_run_late`
    covers sites first run after the compile, including one that sees
    several kinds of receiver and subclasses.
  - A sweep of 51 operations, each in a function's only loop and in a
    loop the function reaches after an earlier loop made it hot
    (`target/mb/i121`), found the later loop 1.4 to 4 times slower for
    anything with a call or an attribute read: `d.get(k)` 275 against
    934 instructions, `l.append(i); l.pop()` 285 against 1,158, a
    property read 220 against 792. The frame JIT lowers each site by
    what the interpreter's cache for it has seen, and it compiled code a
    loop made hot whole, so the later loop's sites got their general
    helpers for good. Code now compiles again, up to twice. A compile a
    loop set off leaves out the blocks that haven't run and whose
    lowering depends on what their call and attribute sites have seen:
    those with an unresolved global, and in the code's first activation
    those after the loop none of whose sites has a cache. The core loop
    runs them and marks each one it reaches; their back edges and their
    entries from native code count toward another compile, at half the
    first one's heat, which takes the marked blocks with their caches
    filled. Code its calls made hot, which already left never-run blocks
    out, compiles those the same way once they get hot. Earlier compiles
    stay alive for the activations and callers' sites still in them, and
    direct calls and the direct entry move to the latest. Later loops
    now run level with first ones or faster: `d.get(k)` 934 to 213
    (CPython 465), append and pop 1,158 to 152 (525), a property 792 to
    161 (441), `t.startswith('a')` 954 to 156 (515), `l.copy()` 2,138 to
    878 (780). The battery reads 0.997 of the build before by
    instructions (`heapq_bisect` 0.92, `file_read_binary_chunks` 0.96)
    and the bench fixtures are level. A first version took an empty
    cache as "hasn't run" in the later compiles too, which cost
    `difflib_ops` 4%: a call of a bound `set.__contains__` fills no
    cache, so blocks that ran every iteration stayed out. Hence the
    marks. `test_code_first_run_after_compile` covers later loops,
    branches first taken after the compile, handlers, a generator
    suspended in a later loop and several receiver kinds at a late site.
  - The same sweep, with one binary operator or one subscript in the
    loop (`target/mb/i122`), found three things tier 2 did worse than
    the frame JIT it had taken the loop from. It rejected any function
    with `>>` or `<<` in it, so `t += i >> 1` ran at 103 instructions an
    iteration; two ints' shifts are typed now, a left shift leaving
    compiled code when it overflows the machine word or its count is
    past 63, a right shift's count clamped, a negative count leaving for
    the `ValueError`: 14 an iteration, and 20 for `(i & 7) << 2` (113
    before). `int ** int` went through the generic operator helper and
    pinned its result (1,048 an iteration, CPython 799); it's a typed
    op with a checked power now, 49, and leaves compiled code for a
    negative exponent or a result past the word. And a loop that reads
    objects by index (`v = names[i & 7]`) and does little typed work
    with them cost 327 an iteration in tier 2 (its generic subscript
    helper, a pin and a release a read) where the frame JIT's in-line
    read takes 149: tier 2 declines such a loop unless its typed
    arithmetic or typed calls outweigh the reads, as it already did for
    loops that chase pointers. In the battery only `difflib`'s
    `find_longest_match` gets that verdict (`difflib_ops` 0.98). The
    frame JIT's rule for code after the loop that made a function hot
    also widened, from blocks with a call or attribute site to any block
    none of whose sites has seen anything: a `for` over a range held in
    a local compiles to its general step without its cache, so an inner
    `for a in range(3): pass` in a later loop went 1,106 to 120
    (CPython 1,012). `test_int_shifts_and_powers_in_loops` covers shift
    counts at and past the word's edges, negative counts, results that
    outgrow the word, powers with negative, big, bool and float
    operands, and items read by index.
  - Two more sweeps, over builtin method calls by the shape of their
    arguments (`target/mb/i123`) and over loops by iterable and length
    (`target/mb/i124`), found the frame JIT's costs sitting next to the
    shapes it had been tuned on. `s.add(i & 7)` cost 750 instructions an
    iteration where `s.add(k)` cost 233 (CPython 498): a method call
    whose argument is an expression took the fused local-method helper,
    which is built for Python methods and costs a builtin about 430.
    Builtin method sites stay off that path now, the method kernels
    take an argument that is one operator on locals and small ints
    (computed in line; anything but two ints goes to the general call),
    and a builtin method loads in line. `s.add(i & 7)` runs in 227,
    `d.get(i & 7, 0)` went 694 to 188 (CPython 601), `s.startswith('ab',
    i & 3)` 764 to 181 (599), `l.insert(0, i + 1); l.pop()` 685 to 313
    (1,020). An argument the kernels can't read in place (an attribute,
    a subscript) reaches the `CALL` with the method and its operands on
    the stack, where the site's helper cost 126 of about 400: compiled
    code now checks the callee and the receiver's kind itself, calls the
    kernel, and releases the operands in line where that is a plain
    decrement. `d.get(o.k, 0)` 429 to 313 (CPython 545), `s.add(tp[1])`
    416 to 300 (454).
    Loops over a dict were the larger find. The interpreter's fast loop
    steps a dict's iterator in place and never settled the site's cache,
    so compiled code tried a list's, a range's and a tuple's step in
    line, then the general helper, then the dict's: 222 instructions a
    key against CPython's 142. The fast loop settles the cache at the
    loop's end, and the dict's step is a leaf now (it called the table's
    indexed read, which also serves tables with lazily removed keys; a
    table without them is read in line) that takes values as well as
    keys; items views and sets got steps of their own. Over 64 entries,
    a whole loop: `for k in d` 14,216 to 9,264 (CPython 9,128), `for v
    in d.values()` 18,925 to 11,950 (10,152), `for k, v in d.items()`
    18,472 to 12,333 (15,367), `for x in s` 13,843 to 10,154 (10,730),
    `[k for k in d]` 17,395 to 11,934 (12,056).
    Short loops pay a loop's fixed costs, which ran a fifth to a half
    over CPython's. `GET_ITER` moves the stack's reference to a list,
    tuple, dict or set into its iterator instead of taking a count and
    giving one back; a loop's own exhausted iterator is freed directly
    rather than through the general release (about 140 instructions of
    finalizer, nesting and kind tests for an object that holds one
    reference); a range's, a set's, a str's and a plain dict's end no
    longer go through the general step; and a dict loop's watch of its
    dict is set by the first step itself and reuses the last loop's
    version cell. An empty list loop went 467 to 379 (CPython 385), four
    items 852 to 764 (729), four dict keys 1,597 to 1,209 (1,087), an
    empty dict 740 to 414 (552), a four-item set 1,199 to 1,018 (1,103),
    four chars of a str 1,267 to 1,149 (960).
    Smaller ones from the same sweeps: an append onto a list with room
    is written in line, for a comprehension's `LIST_APPEND` and for
    `l.append(x)` (`[x for x in l]` over 64 ints 9,807 to 9,209, CPython
    8,817; the append loop 10,574 to 9,602, CPython 13,389); a flush of
    two or three operands to the stack copies them in line in hot code
    instead of through one call (`[(x, x) for x in l]` 25,696 to
    23,311); `t + 'x'` builds its result in one allocation with the
    char count carried over, and a store over a str local that another
    owner keeps is a plain decrement (723 to 503, CPython 596); and tier
    2 takes a single range loop in a function's first activation from
    16K operations of work left, not 64K, which is nearer what its
    compile costs (a 6,000-iteration empty loop 1.54M instructions to
    0.30M whole, CPython 0.97M).
    What these sweeps left: an empty comprehension is still 1.42 times
    CPython (889 against 624, spread over the list's build, its deferred
    tracking and its release), a set comprehension 1.25 (the probe and
    insert), `zip` and `enumerate` over four items 1.2 to 1.3 (their
    constructors), `sep.join` of a built list 1.38.
    `test_method_calls_with_computed_arguments` covers operands of every
    kind, results past the machine word, operators that raise, kernels
    that raise, arguments finalized after each call and receivers of
    several kinds at one site; `test_dict_set_loops_and_appends_when_hot`
    covers dicts with removed keys, subclasses and ordered dicts, size
    and key changes under a loop (the errors and their messages),
    iterators that stay exhausted, and appends of every kind of value.
  - `enumerate`, `zip` and `map` loops went through three to five layers
    a step. A sweep of 26 adapter loops (`target/mb/i125/mp.py`: a `for`
    over each adapter of a 64-item list) found `map(len, rows)` at 1.30
    times CPython and `map(abs, xs)` at 1.33, with `enumerate` and `zip`
    ahead over long lists but behind over short ones, where their
    constructors (the general type call, an argument tuple and a kind
    test for each iterable) cost more than the loop.
    `enumerate(seq)` and `zip(a, b)` of lists and tuples now construct
    through the site's quick constructor, as `iter` and `reversed`
    already did: the cursors are built straight from the operands. A
    loop's pair step reads the inner list or tuple cursor in place
    (`for i, x in enumerate(l)` writes the item and the count to the two
    stores without building the pair; `for a, b in zip(x, y)` likewise),
    and an exhausted loop's own adapter is freed directly with its
    cursors. Four items under `enumerate` went 2,396 to 1,505
    instructions in the container (CPython 1,968) and under `zip` 3,489
    to 2,187 (2,637); 64 items 17,907 to 12,989 (26,653) and 25,010 to
    17,891 (29,269).
    A `for` over `map(f, seq)` steps in place for every callback that
    runs no frame: the compiled loop asks the map for its next result
    directly, which reads the list or tuple cursor by index (the peek
    and advance through the general cursor cost 47 instructions an
    item) and calls a builtin through its leaf kernel, a type through
    its quick constructor, or a compiled leaf function. The kind of a
    builtin was looked up in a four-entry table of weak pointers on
    every call (69 instructions); the entry that answered last is asked
    first. Over 64 items `map(len, rows)` went 37,516 to 25,874
    (CPython 28,806), `map(abs, xs)` 36,840 to 25,154 (27,654),
    `map(str, xs)` 43,760 to 35,162 (59,325), `map(int, strs)` 44,497
    to 36,016 (45,525), a lambda 42,494 to 35,309 (51,679),
    `map(str.upper, names)` 59,282 to 47,420 (42,389) and
    `map(itemgetter(0), pairs)` 41,155 to 33,855 (26,911).
    What's left in this sweep: `map` with an `itemgetter` 1.26 and with
    an unbound method 1.12 (each call still goes through the general
    callback), `sum(map(len, rows))` 1.28 (the sink's own step, not the
    loop's), `filter(None, xs)` 1.06 and a `deque` loop 1.05.
    `test_enumerate_and_zip_loops_when_hot` covers start values, nested
    targets, sources that grow or shrink under the loop, `strict`,
    iterators and cursors kept past their loop, one site over several
    kinds of source, and items that die with a temporary sequence;
    `test_map_loops_with_callbacks_when_hot` covers builtins, types,
    Python functions, getters, partials, bound methods and callable
    instances, one site over several callbacks, a callback that raises
    partway (the rest of the source is left) or raises `StopIteration`,
    a source that grows under its loop and a cursor shared with the map.
  - A call-shape sweep (22 shapes, then wrappers and `*args`/`**kwargs`
    forwarding) found every shape at 0.2 to 0.9 times CPython's
    instructions except calls into a function that takes `**kwargs`:
    its code had no direct entry, so a positional call built its frame
    through the general binder (835 instructions over the same call
    without `**kwargs`, CPython 240) and a keyword call through the
    names binder (1,480 over, CPython 620). Code whose only extended
    parameters are `*args` and `**kwargs` now takes the direct entry: a
    positional call writes the `*args` tuple and an empty dict beside
    its arguments. A `CALL_KW` site whose cache holds a keyword
    permutation enters the callee in line as a positional site does:
    the helper checks the function, its defaults and every permutation
    entry before it moves anything, then writes positional arguments,
    defaults and keywords to their slots and the keywords with no
    parameter into the dict. A callee's `**kwargs` dict that nothing
    else holds at return (the usual wrapper, which only spreads it into
    the next call) is emptied and kept for the next such call instead
    of being freed and allocated again; one the callee returned, stored
    or captured isn't kept. In the container, with CPython 3.14 in
    parentheses: `f(a, b)` into `def f(a, b, **kw)` went 1,984 to 1,493
    instructions (1,348), with a keyword given 2,628 to 1,882 (1,732),
    into `def f(*args, **kw)` 2,045 to 1,539 (1,367); a wrapper
    forwarding `*args, **kwargs` 2,148 to 1,523 (1,456), one counting
    its calls 2,399 to 1,955 (2,192), one called with a keyword 3,229
    to 2,527 (2,761), a forwarding method 4,021 to 3,519 (3,585), and a
    call that leaves a keyword-only default alone 1,033 to 560 (705).
    What's left in this sweep: a pure leaf with `**kwargs` called with
    keywords 1.24 (its keyword binder), a two-level `*args` wrapper
    1.12 (the spread call rebuilds the tuple) and a `*args`-only callee
    1.16. `test_double_star_callees_when_hot` covers positional and
    keyword binding with defaults, call order, methods and closures,
    forwarding wrappers, one site over several callees, functions that
    share code but not defaults, a replaced `__defaults__`, dicts that
    are returned, stored, changed, rebound or captured (a kept dict is
    never handed out twice), 20 keywords then few, recursion, values
    that die with their call, and the binding errors' messages between
    good calls.
  - An idiom sweep (87 cases) put unpacking anything but a tuple or
    list at 2 to 5 times CPython's instructions: `a, b, c = "abc"`,
    `k1, k2 = d` or `x, y = map(int, parts)` left compiled code for the
    interpreter and came back, about 1,500 instructions a round trip.
    Compiled code now unpacks a `str`, `bytes`, `bytearray`, `range`,
    set, frozenset, dict and a dict's views in place, and steps a quiet
    iterator (a list's, tuple's or range's cursor, `reversed`,
    `enumerate`, `zip`, `map` of a callback that runs no frame) up to
    its count and once more for the end. An iterator that comes up
    short or raises partway hands the items it gave to the general
    unpack, which asks the same iterator for the rest, so nothing is
    consumed twice and the error is CPython's. An exact tuple or list
    is tested ahead of the other shapes; a list the stack alone holds
    (`a, b = line.split('=')`) gives its items up instead of copying
    them, and a `for a, b in rows` step takes rows that are lists in
    place as it takes tuples. The same sweep had `t = []` at 536
    instructions against CPython's 344: a list, dict or set literal
    built in hot code now goes into the allocation of the literal built
    just before it when that one is dead with only the collector's
    deferred weak handle left, so a loop that builds and drops a
    container stops paying an allocation, a free and a deferred-list
    entry each time. (Tier 2's code keeps its own sites on the old
    path: its pins keep the previous literal alive, so the check never
    hits there.) In the container, with CPython 3.14 in parentheses:
    unpacking a `str` went 2,178 to 370 instructions (653), a dict
    3,369 to 323 (691), `d.values()` 3,490 to 584 (1,038), `d.items()`
    into pairs 4,191 to 1,034 (1,484), `bytes` 1,722 to 282 (652), a
    set 1,722 to 291 (734), `range(3)` 2,185 to 895 (906),
    `reversed(l)` 3,025 to 1,446 (1,094), `map(int, l)` 4,230 to 2,491
    (1,976), `zip(x, y)` 4,237 to 2,710 (2,200), `enumerate(l)` 4,120
    to 2,528 (1,534), nested tuples 562 to 417 (344), a call's result
    458 to 435 (690), `divmod` 643 to 623 (802), `partition` 740 to 685
    (781), a tuple local 217 to 183 (241), a list local 235 to 190
    (258), and `for a, b in rows_of_lists` 449 to 252 (224). Literals
    in the frame JIT's code: `t = []` 536 to 418 (344), `{}` 662 to 492
    (379), `[i]` 637 to 520 (484), `[i, i, i]` 680 to 557 (557), `{i}`
    889 to 762 (701), an empty list comprehension 852 to 738 (651) and
    one over four items 1,465 to 1,350 (1,211). What's left: unpacking
    a generator 1.99 and `a, *b = s` 1.92 (both still leave compiled
    code), a pair loop that tier 2 compiles 1.74 (its step helper),
    `enumerate` 1.65 and `reversed` 1.32 (building the adapter), and
    the literals' remaining 1.1 to 1.3 (the helper call and release).
    `test_unpacking_other_iterables_when_hot` covers each kind at one
    site and several kinds at one site, fresh and shared lists, rows
    that change length, dicts and views that change, pairs being new
    tuples, native adapters, generators and instances, iterators that
    keep the rest, too few and too many items with CPython's messages,
    a callback that raises partway, literals' identity, `__del__`
    order, weak references and collections between literals.

  - A sweep of generator loops (`target/mb/i129/gen.py` and `sink.py`)
    found three shapes far behind the rest. A generator that only
    passes another generator's items on (`for x in inner(): yield x`)
    resumed its own body for every item to run one `FOR_ITER` and one
    `YIELD_VALUE`: a `for` walk whose loop is over a generator now
    steps that generator where it stands and stores the item in the
    loop's name, the outer frame untouched, through up to eight
    levels, and declines untouched for anything the
    plain resume would treat differently (a frame object, saved
    exception state, a generator over itself, an inner body that can't
    step). A `for` walk also skips the second walk attempt its resume
    made, and `yield from` a list reads the list's cursor in place.
    `for i, x in enumerate(gen)` and `for a, b in zip(gen, xs)` whose
    generator's body calls something went through every step that
    can't take them (five declined probes, then the core loop's lane,
    the adapter's general step, and a tuple that the next instruction
    unpacked): the loop's fused step now recognizes the shape first,
    steps each source through the iterator protocol with the frame
    published, and writes the pair straight to the stack; the core
    loop's lane takes the same shortcut for the interpreter and for a
    loop that keeps the pair whole. In the container, with CPython 3.14
    in parentheses: a generator relaying another's 64 items went 84,316
    to 45,135 instructions (24,891), `yield from` a 64-item list 31,446
    to 26,514 (14,315), `for i, x in enumerate(gen)` with a call in the
    body 3,329 to 1,780 an item (582), and `zip(gen, xs)` 4,249 to
    1,913 (620). What's left is the resume itself, which is flat: a
    body that calls costs about 510 instructions of bookkeeping an item
    on the loop's lazy resume and about 700 when a native adapter
    resumes it (a nested run), a body that doesn't about 280, against
    CPython's whole 270 to 370 an item, and a generator's creation and
    teardown 2,400 against 1,255. Closing that needs a generator's
    activation to stay bound between resumes.
    `test_generators_over_generators_when_hot` covers relays one to
    seventeen levels deep, shared and closed inner generators, a
    generator over itself, raises partway and lifetimes;
    `test_pairs_over_calling_generators_when_hot` covers the counts
    (a start past the machine word included), either source ending
    first and what `zip` leaves of the other, a shared adapter going
    on, a body that steps its own adapter, raises with their
    tracebacks, the body's view of its caller, and `__del__` order.
  - A generator whose body calls anything took none of the fast
    resumes: a `CALL` kept its body off the native steps, because a
    step runs with no activation to raise through or to show as the
    callee's caller. A step now makes the calls that run no frame
    itself (`yield len(x)`, `yield x.strip()`, `yield int(s)`,
    `d.get(k)`): a leaf builtin's body, a builtin method's kernel or an
    exact builtin type's pure constructor on the operands in place,
    with the generator's frame listed for anything that walks the
    stack (a warning's line, `sys._getframe` in a hook the builtin
    reaches). What the call raises is kept on the frame as a pending
    raise and the step stops; the general resume that takes the frame
    next raises it at the call's instruction, so the body's handlers,
    its `finally` blocks, the traceback and the context of whatever
    the consumer was handling are the general loop's own. A callee
    that runs a frame (a Python function, a `__len__` hook) stops the
    step at the call untouched, and a body that keeps stopping there
    is marked, after 64 such stops, as one nothing steps, so its
    consumers go back to the resumes that suit it (a `for` loop's lazy
    one, a pair loop's synchronous one). Callee bodies lowered in line
    are skipped in a step, which has no depth cell or switch for them.
    In the container, an item, with CPython 3.14 in parentheses:
    `for x in gen` with `yield len(x)` went 914 to 683 instructions
    (364), with `yield x.upper()` 962 to 731 (565), a method generator
    yielding `x.strip()` 1,022 to 791 (458), `enumerate(gen)` 1,780 to
    1,187 (582), `zip(gen, xs)` 1,913 to 1,439 (620), a comprehension
    over it 974 to 743 (434), `next(gen, None)` 1,206 to 938 (653),
    `islice(gen, n)` 2,485 to 987 (486), `filter(None, gen)` 2,502 to
    975 (539), `yield from gen` 2,173 to 1,012 (492) and `x in gen`
    1,453 to 889 (526). What's left for these is the resume's own
    bookkeeping, about 280 instructions an item before the body runs,
    and about 200 in the body's compiled code for a loop step, a
    call and a yield.
    `test_generator_builtin_calls_in_steps_when_hot` covers every
    consumer (loops, sinks, adapters, `next`, unpacking, `send`,
    `throw`, `close`), raises with their tracebacks, messages and
    context, handlers and `finally` blocks in the body,
    `StopIteration` turned into `RuntimeError`, `__len__` and
    `__hash__` hooks among builtin items and what they see as their
    caller, `__del__` order, and a warning's line.
  - An adapter over a generator stepped the generator through the
    general step's layers unless it was one of the few shapes with a
    step of their own (`enumerate(gen)`, a two-source `zip`,
    `islice`, `chain`, `filter(None, gen)`): `map(f, gen)` took 2,400
    instructions an item where the generator's own loop takes 680. One
    classifier (`lazy_gen_lane`) now names the step an adapter takes
    from its kind, its sources and its callback, and a loop's helper
    asks it once: `map` (of up to six sources), `filter`,
    `filterfalse`, `takewhile`, `dropwhile`, `starmap`, `accumulate`
    and `pairwise` over a generator call a callback that runs no frame
    (a builtin, a type, a compiled leaf function) in place on the item
    the generator's native step gave; a `zip` of up to six sources and
    a `zip_longest` build their row from cursors read in place and
    generators stepped where they stand; and a source may itself be
    one of these adapters, one level down (`enumerate(zip(gen, xs))`,
    `map(f, filter(p, gen))`, `starmap(f, zip(gen, xs))`). A loop that
    keeps the pair whole (`for t in zip(gen, xs)`) refills its tuple
    in place as the unpacking loops do. The general step
    (`next(m)`, `sum(map(len, gen))`, `any(...)`, a comprehension over
    the adapter) takes the same steps. An item a callback can't take
    in place (it would run a frame, or raise) goes back ahead of its
    source in a wrapper that gives it first and then the source's own
    steps as they are, so the general step makes the call, and what
    the generator returns at its end still rides the adapter's
    `StopIteration` where CPython carries it (not through `chain`,
    `zip_longest` or a strict `map` or `zip`, which clear it). An
    adapter with no generator among its sources, nor among theirs, is
    marked on its first step and never asks the classifier again. In
    the container, an item, with CPython 3.14 in parentheses: `for x
    in map(len, gen)` went 2,399 to 1,390 instructions (713),
    `map(str, gen)` 2,298 to 1,296 (1,094), a Python leaf callback
    2,456 to 1,423 (978), `map(add, gen, xs)` 3,029 to 1,463 (702),
    `filter(str.isdigit, gen)` 2,384 to 1,504 (743), `takewhile`
    2,488 to 1,149 (593), `dropwhile` 2,297 to 1,122 (599),
    `accumulate(gen)` 2,825 to 1,122 (589), `starmap(add, zip(gen,
    xs))` 4,067 to 2,003 (746), `pairwise(gen)` 2,847 to 1,808 (593),
    `zip(gen, xs, ys)` 3,807 to 1,772 (712), `zip_longest` 3,535 to
    2,017 (659), `enumerate(zip(gen, xs))` 4,738 to 1,785 (821), `for
    t in zip(gen, xs)` 2,124 to 1,146 (646), `for t in enumerate(gen)`
    1,717 to 1,044 (604), `sum(map(len, gen))` 1,747 to 1,552 (691)
    and `list(zip(gen, xs, ys))` 1,557 to 1,351 (731); loops over
    adapters of plain lists got a little cheaper too (`map(len, xs)`
    over 64 items 27,668 to 26,207, `enumerate(zip(xs, ys))` 43,806 to
    42,437). What's left is mostly the generator's own resume and
    body (about 500 instructions an item between them), which every
    one of these shares.
    `test_callback_adapters_over_generators_when_hot` covers
    each adapter under every consumer, adapters over adapters,
    callbacks and truth hooks that run Python code or raise partway
    (the item acted on once, the adapter going on after), how far each
    source is consumed when the adapter stops, returned values at the
    adapter's end, `__del__` order, and a generator whose body steps
    the adapter that is stepping it.
  - A class attribute store that replaced one plain value with another
    (`Counted.count += 1` in `__init__`, a flag flipped around a call)
    moved the class's attribute version, and each subclass's, every
    time, so every site that remembered anything under it (a method, a
    field's place, a property's getter, the constructor's plan)
    resolved it again at its next use: a small shapes program whose
    base class counts its instances took 98,885 instructions an
    iteration where the same program without the counter took 38,683
    (CPython: 59,858 and 35,156). A version now records whether anything
    read it in a way that could hold one of the class's plain values
    (`SeenVersion`): `get()` marks it, `peek()` returns a value that
    only compares (a type of its own, so passing it on takes a
    `.key()` for a lookup or a `.quiet()` for a memo that holds a
    function, a descriptor or a position, and the compiler rejects
    anything else), and `stamp()` is the same promise for a memo's
    writer. A store of one plain value over another moves only the
    versions that are marked, the class's own and its subclasses'; an
    unmarked one stands, with every memo under it. Unconverted readers
    still mark, so the rule is safe by default, and the readers on the
    paths that warm up (the interpreter's caches, the frame JIT's site
    memos and miss chains, the leaf plans, the constructor records) are
    converted. A class whose plain values have moved twice gets its
    value memos by position instead (the place in the owner's dict,
    read at each use), so a constant beside the counter still reads
    without a lookup and marks nothing. A build with the `seen-trace`
    feature prints, at exit under `WEAVEPY_SEEN_TRACE=1`, the readers
    that marked a version and how often, which is how the remaining
    ones were found. Three things kept such programs slow after the
    versions held, each fixed here: a site's polymorphic entries, its
    class memo and its property getters filled up with dead versions of
    one class during warm-up and the site took the megamorphic lane for
    good (entries now carry a tag of their class, and a class's new
    version takes its own dead entry's place); the leaf plans' compiled
    helpers marked the version at each miss, which moved it at the next
    store and made the next call miss, until 64 misses in a row revoked
    a sort key's leaf verdict; and the store walked the subclass tree
    at every store to find nothing marked (a process-wide count of
    marks and new subclasses now says whether anything could have
    changed since the last walk). In the container, with CPython 3.14
    in parentheses: the shapes program went 98,885 to 43,699
    instructions an iteration (59,858), three constructors under a
    counting base class 26,427 to 11,652 (16,034), `K(i).get()` with
    `K.n += 1` in `__init__` 6,717 to 2,397 (4,219), handing out ids
    from a class counter 4,500 to 2,388 (3,280), `type(self).n += 1`
    2,960 to 2,063 (2,446) and a classmethod factory that counts 4,559
    to 2,125 (2,578); the same programs without a counter are within
    1%. The stress test written for this (random stores of fifteen
    kinds of value on four classes, every read route, compared with
    CPython in four tier settings) also found a wrong answer that
    predates it: compiled code that read a class's number through an
    instance in line (`self.x`) copied the site memo's first entry
    whenever its version matched, and the memo also keeps functions,
    staticmethods and classmethods, whose reads bind; after `Cls.x`
    became a function, `self.x` gave the raw function, or the
    `staticmethod` object itself. The entry now carries a second
    version that only a value read as it stands sets, and compiled
    code compares that one.
    `test_class_plain_value_stores_when_hot` covers counters through
    the class, `type(self)`, `cls` and a metaclass, each kind of plain
    value replaced and read back through eighteen routes, containers
    freed by the store, subclass overrides and deletions, instances
    that shadow the name, and properties, functions, staticmethods and
    classmethods taking a plain value's place and giving it back.
  - A generator that relays another (`for x in inner: yield x`) had
    two slow shapes left. The first was a tree walked through
    `__iter__`: compiled code's `GET_ITER` on an instance whose
    `__iter__` is a generator function declined whenever it ran in a
    generator's fast step, which parked the frame at a bytecode with
    no native entry, so every later resume of every node's generator
    was interpreted. The helper now makes the generator in place.
    The second was the relay loop itself. Only a body that was
    nothing but the loop stepped its inner generator directly, and
    only one level at a time, each level through its own fast-step
    entry. A scan now records up to four relay loops anywhere in a
    body, and a generator resting in one walks the whole chain of
    resting levels below it in a loop (up to eight), marks each one
    running, steps the innermost, and stores the item in each level's
    loop name on the way back: no frame but the innermost's resumes.
    A whole-body relay retires when its inner generator ends; any
    other level is resumed where it stands, finds the finished
    generator, and what its resume comes to goes up in its place. A
    chain that can't step (the innermost's body makes a Python call)
    declines as a whole with every level untouched, and the lazy
    resumes that follow go down level by level without any of them
    walking its own chain again, which had cost a chain over such a
    body a number of resumes quadratic in its depth. A loop of the
    relay's shape over a range or a list (`for i in range(n): yield
    i`) is dropped from the record after 32 rests, so those bodies
    pay one test a resume. In the container, instructions an
    iteration (CPython 3.14 in parentheses): a 63-node tree whose
    `__iter__` relays its children 819,868 to 249,580 (141,675); the
    same tree with a method call in each node 532,121 to 373,722
    (162,969); one node 3,760 to 2,980 (1,770); eight items through
    three whole-body relays 20,066 to 18,159 (11,006), through six
    33,983 to 27,635 (16,979), through three relays in longer bodies
    30,320 to 23,879 (14,012); three relays over a body that calls
    49,637 to 39,658 (13,894), in longer bodies 86,318 to 47,883
    (16,900). One relay over a generator that walks a 64-item list
    costs 3.7% more than before (45,324 to 46,999), the price of the
    more general level test; `yield from` chains and plain generator
    loops are within 0.6%. What's left is flat: a level resumed
    lazily costs about 700 instructions an item, and a generator
    made, stepped once and retired costs 2,458 (1,308). The
    randomized stress written for this (chains of six kinds of level
    over eight kinds of source and trees, driven by `next`, `send`,
    `throw`, `close`, frame reads and partial drains, compared with
    CPython in four tier settings) also found a wrong answer that
    predates it: `g.send(5)` to a generator not yet started raised
    `TypeError` and then left it marked suspended, so a second
    `g.send(5)` ran the body. It stays unstarted now.
    `test_generator_relay_loops` covers trees through `__iter__`,
    chains of one to twenty levels and their mixes, what each level
    shows meanwhile (its loop name, frame locals, `gi_running`,
    re-entry), ends, raises, `close`, `throw` and `send` through the
    levels, tracing and profiling, and the refused first send.
  - A read through a descriptor cost five times as much inside an
    expression as it did alone. The frame JIT gives an attribute site
    its direct-call cache only when nothing on the value stack is
    still virtual, and flushed the virtual stack ahead of a read only
    at sites the interpreter had seen run a `property`. At
    `t += s.value` of an enum member, `(i, s.value)` or
    `xs[s.value]`, the pending operand left the site without the
    cache, every descriptor lane declined, and compiled code handed
    that one instruction to the interpreter on every pass. The
    interpreter now notes the sites where it runs a Python
    descriptor's `__get__`, and the compiler flushes for those too.
    With the exit gone, three more steps cut the read itself. An
    enum member's `name` or `value` is remembered by the site as the
    member's class's version, the descriptor's class's, the
    descriptor, its getter and the field, and read off the member's
    dict with nothing looked up (a tracer or profiler, which would
    see the two calls, sends the read the long way). Any other
    Python descriptor is remembered with its `__get__` and that
    function's code, so the two class lookups and the checks of the
    function aren't repeated; what the versions don't cover (an
    instance that shadows a non-data descriptor, a replaced
    `__code__`) is tested each read. And a site with either memo
    tries it straight from the fast helper, ahead of some 300
    instructions of lanes that can't answer such a read. Tier 2 had
    its own version of the problem: it kept `t += o.prop` loops,
    whose generic attribute helper evaluates the getter as a leaf
    plan, three times slower than the frame JIT's in-line or direct
    call. An admission rule (`property-bound loop`) now leaves a
    loop with fewer than 24 typed operations for each such read to
    the frame JIT. The same sweep found enum members slow as keys:
    `table.get((state, event))`, `table[state, event]` and
    `(state, event) in table` took the full call and the generic
    hash and compare, since the probe that hashes without a frame
    refused a tuple holding an instance. It now hashes a tuple of
    ints, strings, `bytes`, `None` and instances whose `__hash__`
    evaluates as a leaf (an instance equals only itself there; a
    stored key that would need `__eq__` sends the lookup the long
    way), in `dict.get`, subscripts and membership tests in both
    JITs. `==` and `!=` of two instances whose classes keep
    `object`'s comparison settle by identity ahead of the other
    probes, which serves enum compares and `match` over members. In
    the container, instructions an iteration with the loop's own
    cost included (CPython 3.14 in parentheses): `t += s.value`
    5,802 to 573 (1,474); `(i, s.value)` 5,989 to 883 (1,498);
    `xs[s.value]` 5,974 to 618 (1,522); `x = s.value` 1,068 to 545
    (1,301); `t += o.d` of a Python descriptor 7,231 to 1,032
    (1,175), `x = o.d` 1,341 to 996 (1,002); `t += o.prop` of a
    field getter 656 to 209 (612), of a getter that calls 1,287 to
    343 (967), of one that returns a `len` 1,229 to 448 (744);
    `table.get((s, e))` 3,886 to 1,536 (2,009), `table[s, e]` 5,131
    to 1,500 (1,904), `(s, e) in table` 2,732 to 1,613 (1,879),
    `by.get(s)` 2,768 to 868 (1,507), `(s, 1) in seen` of a set
    1,396 to 918 (1,363); `s == S.RUN` 850 to 632 (739), a
    three-case `match` 1,604 to 1,170 (1,159). A state machine over
    enum members with a transition table went from 2.24 times
    CPython to 0.80. `test_descriptor_reads_in_expressions` covers
    each read context, sites that see several classes, the
    descriptor, its `__get__`, that function's code, the member's
    value and the instance's own attributes changing mid-loop,
    `__get__` raising with and without a `__getattr__` hook, and
    the key lookups against int-like members, members with their
    own `__eq__`, and foreign keys of the same hash.
  - Callbacks kept for later (an event bus's subscribers, a visitor's
    handlers, a context manager's hooks) ran two to three times
    slower than CPython runs them, from four separate causes. First,
    a `functools.partial` took its fast call only over a plain
    function, so `partial(counter.seen, scale=2)`, the usual way to
    register a method with an argument filled in, ran the general
    call under the native `__call__`. It now binds the method's
    receiver ahead of the stored arguments and takes the same lane,
    and `fn(*args, **kwargs)` of a partial that stores keywords alone
    calls the function directly with the partial's keywords bound by
    name. Second, a method that only stores attributes (an "effect
    leaf": `self.n += 1; self.total += x`) can be evaluated with no
    frame, its stores held back until the body ends, and that
    evaluation costs some 1,400 instructions more than running the
    method's compiled body. A plain call site already chose the
    body; the star-call lanes and the partial's call didn't, and now
    do (a star call also fills trailing parameters from the
    function's defaults instead of declining). Third, two readers on
    the constructor's path marked the class's version as seen at
    every construction, although neither remembers a plain value of
    the class by it. Since batch 40 a store of a plain value in a
    class (`Span.depth += 1` in `__enter__`, an instance count in
    `__init__`) leaves an unseen version standing, so those marks
    made each such store move the version, and with it every method,
    field and constructor memo of the class, once for each instance
    made. Both readers now compare without marking. Fourth, a site
    that reads `type(x).__name__` over several classes, which is
    what a visitor's `getattr(self, "visit_" + type(node).__name__)`
    and most logging and `repr` code do, kept replacing a one-class
    memo. A class now carries a stamp of the version at which its
    name was found to be its own (plain `type` for a metaclass, no
    renamed entry in its dict), and the read answers from the stamp
    with no lookup, for any number of classes at one site. In the
    container, instructions an iteration with the loop's own cost
    included (CPython 3.14 in parentheses): `p(x)` of a keyword
    partial over a bound method 5,956 to 2,857 (2,664); `fn(*args)`
    of that partial 8,799 to 2,086 (2,743); an event bus's
    `emit(ev, *args, **kw)` to such a partial 12,353 to 3,774
    (4,370), to a bound method 5,956 to 3,787 (4,500), with
    positional arguments only 4,062 to 3,038 (3,299); `fn(*args,
    **kw)` of a bound method 2,670 to 1,690 (2,371), `fn(*args)`
    2,388 to 1,331 (1,426), of a plain function 1,146 to 707 (874);
    `with Span(log, "a") as a:` over a class that counts in its hooks
    15,283 to 4,558 (7,026); `node.__class__.__name__` 676 to 427
    (630); `"visit_" + type(node).__name__` 1,179 to 886 (1,010); a
    visitor's dispatch 2,684 to 2,386 (2,704). Of the mini programs,
    the event bus went from 1.90 times CPython to 0.88, nested
    context managers with a depth counter from 2.21 to 0.78, and the
    expression visitor from 1.23 to 1.05.
    `test_callback_partials_and_class_counters` covers partials over
    bound methods, functions, builtins, classes and other partials,
    their keywords changed between calls, argument errors that keep
    raising, star calls with defaults, keyword-only parameters and
    heap arguments, counters per subclass, a class constant, an
    `__init__` and a setter replaced after warm-up, and class names
    over many classes, after renames and through a visitor whose
    methods come and go.
  - Pipelines over the `operator` module's callables, memoizing
    wrappers and a group of standard-library idioms that each left
    compiled code or ran a Python-level loop, found by a third set of
    mini programs and per-piece sweeps (`operators` was 2.38 times
    CPython, `decorators` 1.95). `map(methodcaller("upper"), xs)`
    called the method through the general call for every item; a
    drain of a `map` over a list's, tuple's or range's cursor, or
    over another adapter, now settles the callback once (a leaf
    builtin, an `itemgetter` or `attrgetter`, or a `methodcaller`
    whose method is a leaf builtin of the item's kind, remembered by
    kind) and applies it in place, and `sum`, `reduce` and `starmap`
    take the same settled callbacks (`operator.and_`, `or_` and `xor`
    joined the in-place binary operators). A wrapper that looks its
    arguments up in a dict and calls `fn(*args)` on a miss lost the
    star call's direct entry whenever the wrapped function had been a
    pure leaf that later gave up its verdict (a recursive function
    does on its first deep call); the star-call lanes now treat a
    function whose leaf evaluation gave up as the compiled body it
    is. `g.close()` runs at the call site through the same unbound
    builtin `g.send` uses. `b"name%04d" % n` formats a zero flag and
    a width in place. `==` of nested lists, tuples and dicts whose
    elements are containers compares them in one native walk instead
    of leaving for the general compare at the first nested element.
    `accumulate` over another adapter, `chain` over ranges, a
    two-name loop over `product` of two pools or `combinations(xs,
    2)`, and `zip_longest` past its shorter source step in place.
    `deque(range(n), maxlen=m)` builds natively from a short range,
    in tier 2's keyword call as well as the frame JIT's, and
    `d.extend(range(n))` likewise. A star call of a builtin method
    whose leaf half declined (`s.union(*maps)` over dicts,
    `s.intersection(*sets)`, `ChainMap.__len__`'s
    `set().union(*self.maps)`) runs the method's body in place where
    it left compiled code. A method read off a constant (`", ".join`
    kept in a local, `"{} {}".format(*xs)`, `(1, 2, 3).index`) left
    compiled code at the read because the constant wasn't on the
    frame's stack yet; it's now put there first. And
    `OrderedDict.update` (so the constructor too) steps a generator
    of pairs natively, each pair stored as it arrives, an item that
    isn't an exact two-item tuple handed back to the Python loop,
    which goes on from where the generator rests; other iterators'
    pairs are stored by one native call each. In the container,
    instructions an iteration (CPython 3.14 in parentheses):
    `map(methodcaller("upper"), xs)` 3,956 an item to 772 (749);
    `sum(map(itemgetter("v"), rows))` 9,638 to 6,388 (5,074);
    `reduce(operator.xor, vs, i)` 8,376 to 2,741 (4,668);
    `starmap(operator.mul, zip(xs, ys))` 17,129 to 14,396 (5,756);
    a memoizing wrapper over a recursive function 15,112 to 8,300
    (8,766); `g.close()` 5,459 to 2,828 (1,563); `b"name%04d" % n`
    5,366 to 1,177 (1,805); `!=` and `==` of two nested
    configurations 16,506 to 3,816 (4,279);
    `list(accumulate(chain(range(5), range(3))))` 23,572 to 10,350
    (5,638); `sum(a * b for a, b in product(range(4), repeat=2))`
    25,629 to 15,638 (13,507); `deque(range(10), maxlen=12)` 10,404
    to 3,186 (3,682), and a program that rotates, extends and reads
    one 19,381 to 9,153 (5,550); `s.union(*maps)` 6,805 to 3,712
    (2,288); `s.intersection(*sets)` 8,617 to 5,429 (2,590);
    `len(chainmap)` 9,809 to 5,212 (3,236); `"{} {}".format(*xs)`
    3,910 to 2,234 (2,298); `j = ",".join; j(xs)` 3,125 to 1,718
    (1,343); `OrderedDict((w, len(w)) for w in words)` over eleven
    words 38,856 to 27,447 (19,383). Still behind and flat: a
    non-blind `except` in a directly entered callee (a `try:
    return cache[a]` memo's miss, 6,958 against 3,924), a
    generator's creation, close and `StopIteration.value`, and
    `OrderedDict`'s store itself, which keeps two tables (620
    instructions a new key). `test_operator_pipelines_and_memo_wrappers`
    covers the settled callbacks over every item kind and their
    errors, wrappers whose functions change shape, nested equality
    with elements that define `__eq__`, the adapters mixed with
    `next`, star calls whose arguments raise or run code, bounded
    deques from short, long and big ranges, zero-padded bytes
    formats, and `OrderedDict` sources that yield odd items, raise
    partway, read the dict or feed themselves.
  - Numeric vector idioms, comparisons of `Fraction`s, folds over
    several sets, and `except` clauses that store into a dict, found
    by sweeps of dot products, number-tower operations and memoizing
    wrappers. `math.sumprod(xs, ys)` stepped both arguments through
    the general iterator protocol, 400 instructions an item for a
    guard that serves steps that run code; two exact lists or tuples
    of machine ints, or of floats from the first pair on, are now
    summed where they lie with the same exact accumulators, and any
    native loop over a list's, tuple's or range's own cursor takes
    its items without the guard. `sum(map(operator.mul, xs, ys))`,
    `sum(starmap(operator.mul, zip(xs, ys)))` and `list(map(f, xs,
    ys))` read the builtin and both cursors once for the whole fold;
    `starmap` over a `zip` of two cursors no longer builds a pair to
    unpack it; `list(accumulate(xs, operator.mul))` (or `max`) runs
    the builtin's body item by item with no adapter step between.
    `max(range(len(xs)), key=xs.__getitem__)` called the bound method
    through the general call for every index: a list's or tuple's
    `__getitem__` has a leaf half for a machine int, `min` and `max`
    settle a bound builtin key once, and two float keys compare in
    line. `f > 1` of a `Fraction` left compiled code three times a
    comparison: the compare site held the running total as a copy
    still to be made, so it got no direct-call record for `__gt__`;
    a site that has run an instance's comparison method now puts
    what lies below its operands on the frame's stack first, and
    `other.denominator` of an int (and `numerator`, `real`, `imag`
    of ints, floats and complex numbers) is computed at the read
    where it left compiled code every time. `a.intersection(b, c)`
    and `a.difference(b, c)` of sets fold over the operands' tables
    in one native call each, as `union` did. And an `except` clause
    whose body stores into a dict ran with its exception built,
    pushed and released, and in a directly entered function with its
    frame registered for the traceback: some 3,600 instructions more
    than a clause that only assigns. The clause that can't observe
    its exception may now also read globals, copy a value, build a
    short list or tuple, and store into an exact dict by a key that
    hashes natively when the store displaces nothing that would die
    there (`counts[k] = 1`, `groups[k] = [v]`, `seen[a, b] = 1`,
    `v = cache[k] = default`); a `__setitem__`, a key's `__hash__`,
    a displaced value's finalizer or an error the store raises still
    sees the exception. In the container, instructions an iteration
    (CPython 3.14 in parentheses): `math.sumprod(xs, ys)` of twelve
    floats 14,649 to 2,533 (2,876); `sum(starmap(mul, zip(xs, ys)))`
    21,778 to 9,569 (7,321); `sum(map(mul, xs, ys))` 11,114 to 8,525
    (5,729); the argmax 11,130 to 4,848 (4,961);
    `list(accumulate(xs, mul))` 10,997 to 7,952 (6,113); `f > 1` of
    a `Fraction` 12,420 to 3,203 (3,890); `s.intersection(*sets)`
    5,457 to 2,852 (2,590); `s.intersection(a, b)` 5,954 to 2,105
    (2,394); `s.difference(a, b)` 5,458 to 2,179 (1,894); a miss
    whose clause stores `d[k] = 9` 5,439 to 2,872 (2,843); counting
    eight words with `try: d[w] += 1` / `except KeyError: d[w] = 1`
    19,304 to 12,871 (11,079); grouping them with `d[w] = [i]` 20,350
    to 14,252 (11,925); `x = d[w] = i` 17,436 to 11,712 (11,330). A
    clause whose body calls (a memoizing wrapper's `v = cache[a] =
    fn(*a)`) still builds its exception: 5,640 against CPython's
    3,250.
  - Callbacks with short loops, copies and drains of dicts, sets and
    views, wide `zip`s and `Match.expand`, found by sweeps of callbacks
    under native drivers, of dict and set consumers and of matrix
    transposes. A function whose loops run 16 iterations or fewer a call
    is the frame JIT's: tier 2's loop code costs more to enter than such
    a loop repays. A direct call honored that, but tier 2's entry from a
    native driver (`map`, `filter`, a `key=`) and the frameless entry's
    admission test didn't, so such a callback ran tier 2's body at every
    call, or the framed call around it. Both now read the same measure,
    and a positional call from a native driver goes straight to the lean
    frame when the callee has frame-JIT code. (A call from other tier-2
    code keeps tier 2's body: charging it as well cost the `fannkuch`
    fixture's kernel, whose loop seldom runs, 46% in instructions.)
    `list(d.values())`, `list(d.items())`, `tuple(d)`, `tuple(s)`,
    `list(s)`, `set(d)`, `frozenset(d)`, `[*d]`, `(*d,)`, `{*d}`,
    `xs.extend(d)`, `s.update(d)` and `sep.join(d)` of an exact dict,
    set, frozenset or view stepped the source through an iterator with
    its guard; they now copy its entries in one pass (a set from a
    dict's keys reuses the hashes the dict holds, and compares nothing),
    and `any` and `all` of one read its truths where they lie. The
    drains that took a list's or tuple's cursor in one pass take a
    dict's, a view's or a set's as well, when its table is unchanged
    since the cursor was made: `list(zip(d, e))`, `list(enumerate(d))`,
    `dict(enumerate(d))`, `list(reversed(d))`, `list(iter(d))`,
    `sorted(iter(s))`, `chain(d, e)`, `islice(d, n)` and `accumulate`
    over one read the table's entries where they lie, bounded by the
    rows wanted, with the cursor's end step taken as the per-item steps
    take it (a source after the first exhausted one keeps its last
    step, and still reports a later change of size). `zip` of more than
    eight sources (`zip(*rows)`, a transpose) missed both the one-pass
    drain and the per-step fill, which were built for eight; both now
    take any width, a step gathering every cursor's next item in one
    pass over cursors nothing else holds. `list(range(n))` in the frame
    JIT built its ints through wide arithmetic and a type-site lookup;
    it, `tuple(range(n))` and `set(range(n))` of a short range fill
    machine ints directly. A drain of `map` over one source or of
    `filter` skips the probes that serve pairs, and a callback
    instance's kind (`itemgetter`, `attrgetter`, `methodcaller`) comes
    from a per-class memo instead of three method lookups.
    `Match.expand(template)` ran the template parser's Python at every
    call; the parsed template is now cached with the pattern and
    expanded natively, the Python body kept for a template that doesn't
    parse. In the container, instructions a call or an iteration
    (CPython 3.14 in parentheses): `list(map(f, xs))` of a function
    with a short loop, an item, 3,142 to 2,325 (1,597); with a `while`
    2,039 to 1,780 (1,348); `filter` 2,118 to 1,868 (1,361);
    `max(xs, key=f)` 3,112 to 2,437 (1,597); `m.expand(template)`
    55,343 to 2,173 (3,105); `list(d.values())` 2,475 to 1,645 (1,661);
    `list(d.items())` 2,944 to 2,116 (2,166); `tuple(d)` 2,251 to
    1,023 (1,365); `tuple(s)` 2,245 to 1,023 (1,394); `list(s)` 2,156
    to 1,281 (1,478); `set(d)` 2,229 to 1,588 (1,525); `frozenset(d)`
    2,039 to 1,411 (1,529); `set(d.keys())` 2,586 to 1,947 (2,167);
    `all(d.values())` 3,590 to 959 (1,548); `any(d.values())` 2,374 to
    923 (1,312); `[*d]`, `(*d,)` and `{*d}` together 9,642 to 4,724
    (3,317); `",".join(d)` 3,774 to 2,818 (2,367); over ten-entry
    tables, `list(zip(d, e))` 14,744 to 6,710 (6,298); of two dicts and
    a set 25,189 to 8,028 (7,426); of a dict and a list 13,976 to 6,470
    (5,878); `list(zip(s, s))` 11,720 to 6,579 (6,441);
    `list(enumerate(d))` 10,684 to 5,210 (4,787); `dict(enumerate(d))`
    13,366 to 5,624 (6,472); `list(reversed(d))` 7,262 to 3,999
    (3,086); `list(iter(d))` 7,134 to 3,595 (2,669); `sorted(iter(s))`
    6,204 to 3,748 (5,210); `list(chain(d, e))` 17,426 to 5,409
    (5,146); `list(islice(d, 4))` 7,529 to 3,955 (2,969);
    `list(accumulate(d.values()))` 12,141 to 6,882 (4,660);
    `list(zip(*rows))` of twelve rows of six 34,098 to 12,426 (8,432);
    of forty of eight 90,742 to 33,096 (26,987); of a hundred of ten
    324,361 to 82,592 (76,612); `for col in zip(*rows)` over the twelve
    28,966 to 14,584 (8,324); `[sum(col) for col in zip(*rows)]` 31,751
    to 17,323 (15,093); `tuple(range(7))` 2,550 to 1,634 (1,774);
    `set(range(7))` 4,691 to 3,016 (2,696); `list(range(0, 40, 3))`
    2,183 to 1,572 (2,565). Still behind: a callback with a loop under
    a native driver pays some 700 instructions of frame set-up and
    release a call around its body, and `reduce` of one gained nothing;
    a `for` loop over `zip` of two dicts (14,904 to CPython's 7,143),
    `pairwise`, `filter` and `map` over a dict's cursor and anything
    over an `OrderedDict`'s still step through the guarded path, and a
    `for` loop over a transpose is at 1.75 times CPython.
  - Callbacks that aren't leaves under native drivers, and `defaultdict`
    factories that run code, found by a sweep of key functions,
    comparison methods and itertools callbacks whose bodies call or
    loop. A function that can't be evaluated frameless (it calls another
    function, or loops) ran as a full bound call from `map`, `min`,
    `sorted`, `reduce` and the itertools adapters: a scratch vector, the
    binder's layout, a frame from the pools, and the same again to give
    it back. The interpreter now keeps the last such activation's whole
    lean frame per code object (two of them, so `map(f, map(g, xs))`
    keeps both), rewrites only its borrowed globals, builtins and cells
    for the function at hand, and runs the frame JIT's body over it; a
    frame that anything captured (a traceback, `sys._getframe`), a call
    that raised and a call with any other number of arguments go the
    usual way. Nothing of the function is held between calls, so
    functions, closures and arguments die when they did. Code with a
    kept activation skips the frameless probes that had declined it at
    every call. Tier 2's frameless entry leaves loop-free code that
    constructs an instance, or calls a function tier 2 itself leaves to
    the frame JIT (`lambda a, b: a + f(b)` where `f` has a short loop),
    to the frame JIT, where each inner call had cost tier 2 its
    framing; code that calls itself, or only functions tier 2 enters
    natively, keeps tier 2's body (leaving every loop-free caller to
    the frame JIT ran the `fib` fixture at 7.7 times the instructions).
    The general
    itertools step reads its state without a guard when nothing else
    borrows it, and `takewhile`, `dropwhile`, `filterfalse`, `starmap`
    and `accumulate` take a list's, tuple's or range's next item in one
    view. `d[key]` of a `defaultdict` whose factory is a lambda, a
    function, a class or a `partial` left compiled code at every miss
    and went through the generic instance paths; the frame JIT's
    subscript helper now runs the native `__missing__` where the read
    stands, with the factory's call nested in it, and `__missing__`
    stores a natively hashed key with one probe. Instructions an item
    in the container, before, after and CPython 3.14's:
    `min(xs, key=f)` of a key that calls a function with a short loop
    3,336, 1,280 (923); `sorted(xs, key=f)` 3,509, 1,441 (970);
    `reduce(f, xs)` 3,145, 1,168 (933); `list(map(f, xs))` 3,354, 1,276
    (1,014); of a constructor 3,720, 2,311 (1,724);
    `bisect_left(xs, v, key=f)` 2,386, 1,144 (642);
    `list(takewhile(f, xs))` 4,265, 1,980 (1,007);
    `list(accumulate(xs, f))` 4,342, 2,136 (1,104);
    `starmap` 4,586, 2,296 (1,051); `groupby` with a key 4,618, 2,524
    (1,229); `any(map(f, xs))` 3,776, 1,698 (943); a miss of
    `defaultdict(lambda: 0)` 8,879, 1,851 (1,300); of
    `defaultdict(lambda: [])` 9,526, 2,478 (1,442); of a class 11,526,
    4,342 (2,187); of a function 10,831, 3,114 (1,972); of a `partial`
    11,826, 4,759 (2,395); a nested `defaultdict` of `defaultdict(int)`
    12,023, 4,326 (2,623). Two bugs turned up on the way, both older
    than this work. `dict.__getitem__(d, key)` and
    `super().__getitem__(key)` of a `dict` subclass skipped
    `__missing__` (a `defaultdict` subclass that wraps `__getitem__`
    raised `KeyError`): the type's method shim handed the native the
    instance's payload, so it never saw the class. And a comparison
    method that had warmed as a pure leaf ran frameless under
    `sys.settrace`, so the tracer missed its call; every frameless call
    now declines while a trace or profile function is set. Still
    behind: what a kept activation's call costs is now the run layers
    under it (about 425 instructions of set-up around the compiled
    body), the itertools adapters' step plumbing (about 450 an item),
    a Python `__hash__` and `__eq__` under set construction (2.4
    times CPython), and the native-method protocol around a
    `defaultdict` factory (about 600 a miss).
  - Named tuples under `<`, and dunders and callbacks that native code
    reached the long way, found by two sweeps (user classes behind
    native drivers; dataclass and named tuple operations). `p < q` of
    two named tuples had no native answer at all: the plain comparison
    declined every ordering of two instances, so each one went through
    the general comparison's payload lane and back into itself. Two
    instances of one tuple or list subclass that keeps its base's six
    comparisons now compare as their payloads in the plain comparison;
    a sort whose items are all instances of one such tuple subclass
    sorts by the payloads with the comparison the pre-sort check picks
    for tuples; the general comparison tries the native sequence
    comparison for two exact tuples or lists before its protocol
    layers; and `heapq` and `bisect` try the plain comparison before
    the general one. `abs(v)`, `operator.neg(v)` (and `pos`, `invert`)
    and the `__float__` or `__index__` behind `math.sqrt(v)` of an
    instance whose class defines the method in Python looked the name
    up twice, built a bound method and made a general call of it; they
    now call the class's function directly, found once per class
    version, as `hash` and `next` do. A callback whose trailing
    parameters take defaults (`lambda x, k=k: f(x) * k` under `map`)
    runs in its kept activation with the defaults filled from the
    function at each call, where the binder's keyword path ran; a
    callable instance whose `__call__` is a Python function takes the
    kept activation as a bound method does. `"%s" % obj` and
    `"%s=%r" % (name, obj)` of an instance with a Python `__str__` or
    `__repr__` left compiled code at every pass; the frame JIT's
    operator fallback now runs `str`'s `%` where the read stands, with
    the frame synced as an in-place operator's fallback syncs it.
    `Counter(keys)` and `Counter.update(keys)` of instances with a
    Python `__hash__` hash each key once and probe once (CPython's
    count: twenty hashes for twenty keys, where the get and the store
    made forty). A method that had only ever run frameless before it was
    compiled (an `__iadd__` that stores) reads its `__slots__` members
    through the general helper, whose slow chain now tries the site's
    slot entry first. Instructions an item in the container, before,
    after and CPython 3.14's: `p < q` of named tuples 2,032, 610
    (424); `sorted(pts)` 595, 304 (347); reversed 759, 470 (383);
    `min(pts)` 714, 415 (324); a heapify and pop of twenty 1,885,
    1,179 (733); `bisect_left(pts, p)` 4,461, 3,305 (1,791);
    `list(map(abs, objs))` 2,584, 1,764 (940);
    `sorted(objs, key=abs)` 2,494, 1,674 (963);
    `map(operator.neg, objs)` 3,689, 3,043 (1,795);
    `map(math.sqrt, objs)` 2,252, 1,629 (1,122); `"%s" % obj` 3,991,
    2,840 (2,078); `map(lambda x, k=k: f(x) * k, xs)` 2,270, 1,322
    (1,055); `map(obj, xs)` of a callable instance 2,296, 1,708
    (1,424); `Counter(keys)` 3,547, 2,081 (1,913); `t += v` of slotted
    vectors 2,309, 2,095 (1,163). Still behind, with no single cause
    (each layer costs about a hundred instructions): `==` of two named
    tuples (752 against 333), `max(a, b)` of two instances, `sum` and
    `reduce` over instances with a Python `__add__` (1.7 times),
    `zip` over a user iterator (2.3 times), unpacking through a
    generator `__iter__` (2.4 to 2.8 times), `range(obj)` through
    `__index__` (3.5 times), and callbacks with `*args` or
    keyword-only defaults. One divergence turned up and is not fixed:
    after `f.__defaults__` is rebound, the function's original default
    objects stay alive until the function dies.
  - `obj.__dict__ = d` aliases `d`, and what the sweeps behind it
    found. A test written for a `__dict__` read lane showed that an
    assignment to `__dict__` copied the dict's entries into the
    instance's own, a divergence the setter's comment recorded: the
    attribute-dict idiom (`self.__dict__ = self` in a dict subclass)
    lost every key set after construction, and a shared-state class
    (`self.__dict__ = self._state`) shared nothing. The instance's dict
    pointer can now be replaced: the assigned dict becomes the
    instance's own, the split values or the dict it replaces are
    released (a replaced dict nothing else holds is emptied at once, as
    CPython frees it, and its shell is kept until the instance dies,
    because Rust frames below the assignment may hold references taken
    through the instance), and `del obj.__dict__` gives the instance a
    fresh dict when something else holds the old one instead of
    clearing it under its other holders. The collector already walked
    shared instance dicts; an aliased exact dict is tracked as a
    candidate of its own (one edge from each instance that holds it), a
    dict subclass whose `__dict__` is its own payload is walked once,
    and a dict that still guarded another instance's deferred tracking
    hands that instance over first. Another instance's dict payload, an
    instance with a C body and free threading still copy. On the
    performance side: `==` and `!=` of two named tuples of one class go
    to the payload comparison ahead of four class probes and a
    recursion, in the plain comparison and at the compare site's entry,
    and the class's "compares as its payload" verdict is one word on
    the class instead of a probe of the verdict memo (some sixty
    instructions); `obj.__dict__` at a site that reads that name is
    tried first in the slow chain, where it stood behind a dozen lanes
    that can't answer it; `min` and `max` skip the plain-comparison
    probe for plain instances, whose own method decides; and the
    `__slots__` lane batch 49 put first in the slow chain is tried only
    for a class that lays members out. Instructions in the container,
    before, after and CPython 3.14's: `p == q` of named tuples 756, 519
    (333); `p < q` 610, 542 (424); `obj.__dict__` 736, 360 (344);
    `min(objs)` of instances with a Python `__lt__` 1,180, 1,126 an
    item (1,486). Two more sweeps (inheritance and class machinery, 58
    cases; stdlib helpers such as `os.path`, `pathlib`, `urllib.parse`,
    `random` and `inspect`, 97 cases) found little else that isn't a
    flat layer: `list[int]` builds its alias as a five-key namespace
    dict (3.8 times CPython), `isinstance` against a runtime-checkable
    protocol runs `typing`'s Python (2.2 times), and a property that
    calls another property (`UUID.hex`, `PurePath.parts`) pays about
    300 instructions in the out-of-line direct call each time.
  - Batch 51 (2026-12-10) came from three more sweeps (regex, numbers,
    I/O and typing, 75 cases; dataclasses, ABCs, enums, `functools` and
    `contextlib`, 90 cases; reads of function, class, module and code
    attributes, 36 cases). The largest finds were in tier 2's admission
    rules and in attribute reads no lane served. A loop that stores
    into, or tests membership of, a container whose type the analysis
    doesn't know ran in tier 2 through the generic helpers, which make
    a general call of a class's Python `__setitem__` or `__contains__`
    where the frame JIT's site calls it directly: such stores and tests
    now count as untyped reads do, and the rule weighs each loop by its
    own blocks, so a typed call in an outer loop (a constructor) no
    longer admits an inner loop of them. A method call site compiled
    for the fused leaf attempt kept setting the evaluation up after the
    leaf's plan had given up (`Mapping.get`, whose `self[key]` runs a
    Python `__getitem__`): the site now skips a plan that gave up, and
    the dead second try of a native method behind it is gone. A read of
    a function's attribute (`f.__name__`, `f.__doc__`, `f.__dict__`,
    `f.__wrapped__`, `f.__code__`, an attribute a decorator set) is
    answered at the head of the frame JIT's attribute helpers, where it
    went down the instance lanes' whole miss chain first, and so is
    `module.__dict__`; `hasattr(f, name)` that misses hashes the name
    once, from the string's cached hash. `dict[str, int]` and the other
    builtin containers' aliases are built in place from a four-name
    dict copied whole, where the subscript left compiled code at every
    pass. `==` of two instances of one class asks the class's identity
    verdict once. A `Level.MID + 1` of an `IntEnum` computes on the
    machine payloads without re-entering the general helper. Big ints
    of up to 128 bits add, subtract and multiply through `i128`, and
    their decimal text is produced on the stack for up to four limbs.
    `frozenset.__contains__` held as a bound method (`keyword.iskeyword`)
    has a leaf half, and `__contains__` called with a wrong number of
    arguments raises instead of ignoring the rest. `random.random()`
    reads its state where it lies instead of looking the slot up by
    name; a match with many groups fills its spans in one pass;
    `writelines` appends each line through the in-memory fast paths and
    walks a list or tuple by index; and `d.__dict__` of a dict subclass
    after `self.__dict__ = self` is `d` itself. Instructions in the
    container, before, after and CPython 3.14's: `m[j] = j` of an
    instance with a Python `__setitem__` in a nested loop 2,255, 1,162
    (1,059); `j in m` of one with `__contains__` 1,354, 857 (776); of a
    dict subclass's instance 822, 337 (431); of a dict held in a local
    264, 217 (263); `m.get(j)` of a `Mapping` subclass 1,384, 985
    (954); `f.__name__` 778, 441 (319); `f.__dict__` 756, 426 (347);
    `f.__code__` 710, 377 (386); `f.__globals__` 699, 365 (175);
    `wrapped.__wrapped__` 859, 528 (414); `functools.__dict__` 2,113,
    377 (346); `hasattr(f, "__wrapped__")` that misses 1,238, 989
    (559); `dict[str, int]` 5,318, 1,973 (1,239); `c == Color.GREEN`
    702, 624 (471); a `match` over enum members 1,114, 979 (794);
    `Level.MID + j` 725, 697 (439); `str(10**20 + i)` 2,712, 1,726
    (1,089); `b + b` of such ints 885, 759 (400); `b * 3` 778, 716
    (518); `keyword.iskeyword(w)` 894, 603 (578); `rng.random()` 720,
    642 (532); `StringIO.writelines(lines)` 1,215, 564 a line (570); a
    match with nine groups 6,683, 6,346 (5,109). What the sweeps left:
    an iterator class's Python `__next__` (1,560 against 1,081, the
    effect leaf's pending stores), weak reference creation and calls
    (2.2 times), `IntEnum` comparisons (1.58 times), `Sequence`'s mixin
    `__contains__` and `__reversed__` (1.5 times), `f.__defaults__`
    (a new tuple each read) and bound-method attribute reads.
  - Batch 52 (2026-12-10) came from a sweep of the type-check idioms
    (54 cases: `type(x) is C`, `isinstance`, `hasattr`, `getattr` with
    a default, `callable`, `bool`, reads of a class's names). The
    frame JIT's load of the global `type` or `isinstance` whose
    argument is a local now answers the whole test from the load's own
    cache, past the call and the comparison: `type(x)`, `type(x) is C`
    and `is not`, `== C` and `!= C` where both classes compare by
    identity, `type(x) in (A, B)` of up to four, `isinstance(x, C)` and
    `isinstance(x, (A, B))` of up to four, the classes read through the
    constants and the namespace entries the load's stamps prove unmoved.
    Each had pushed the builtin, made a call through the leaf table and
    then compared. A builtin type called on a local (`bool(x)`,
    `int(x)`, `float(x)`, `str(x)`, `tuple(x)`, `list(x)`) is fused the
    same way where the type has a constructor that runs no code. A pass
    the shape can't answer pushes the global and runs the instructions
    as they stand; a shape that keeps declining is dropped for the next
    narrower one. The truth of an instance asks its class's own
    always-true verdict first, where instances of several classes in
    turn changed the one answer the interpreter kept at every test. A
    `hasattr` or a `getattr` with a default that misses a dunder is
    answered from a verdict kept on the class: for a builtin value
    (`hasattr([], "__wrapped__")`), for a Python class's instance the
    class's own verdict leaves open (one with a builtin base), for a
    builtin exception's instance, for a Python function's bound method
    and for a builtin function. Each of these had raised and caught an
    `AttributeError`. `hasattr(f, "__call__")` of a function, a
    builtin, a method or a plain class is answered at once, and so is
    `getattr(x, "__class__")`. `type(x).__qualname__`, `.__module__`
    and `.__mro__` at a site that sees many classes are kept per class,
    valid while the class and its metaclass stand unchanged, where each
    class in turn replaced the site's one memo. Instructions an item in
    the container, before, after and CPython 3.14's: `type(v) is int`
    448, 309 (256); `type(v) == str` 780, 389 (362); `type(v) in (int,
    float)` 1,170, 439 (709); `isinstance(v, str)` 489, 384 (287);
    `isinstance(v, (int, str))` 1,016, 635 (932); `isinstance(v, (C,
    D))` 1,038, 553 (875); `isinstance(v, type)` 695, 335 (294);
    `isinstance(v, B)` 500, 396 (382); `bool(v)` 739, 305 (301); `not
    v` 289, 185 (184); `getattr(v, "__class__")` 2,069, 518 (460);
    `getattr(v, "missing", None)` 1,014, 673 (470); `type(v).__mro__`
    1,682, 583 (344); `type(v).__module__` 1,510, 436 (431);
    `type(v).__qualname__` 1,182, 450 (539); `hasattr(v, "__iter__")`
    over mixed values 2,063, 632 (527); of a list 4,151, 493 (677); of
    an exception 4,750, 711 (379); of a builtin function 3,280, 610
    (373); `hasattr(v, "__len__")` 1,333, 640 (527); `hasattr(v,
    "__call__")` 1,077, 634 (452). What the sweep left: `callable(v)`
    (378 against 236), `hash` of an instance (623 against 414),
    `hasattr` of a builtin's bound method (it still raises), and the
    floor of the fused tests themselves, where the loop and the
    helper's entry are most of what remains.
  - Batch 53 (2026-12-10) took the rows the batch 52 sweep left and the
    worst rows of a 153-case sweep of single operations. `hasattr(x,
    "name")`, `getattr(x, "name")` and `getattr(x, "name", constant)`
    of a local are fused into the frame JIT's load of the builtin, as
    the type tests are, and each site keeps a memo of how its class
    answers the name: the place of an instance's value, a `__slots__`
    member, a miss (proved by the instance holding none of the names
    past those the class had when the memo was made), a plain value or
    a function on the class, or a property whose getter is a pure leaf.
    The memo is stamped with the class's version and is never kept for
    exception classes, instances with a native body, a free-threaded
    build or a watched class. `callable`, `id`, `hash`, `abs`, `ord`
    and `chr` of a local are fused too. A `for` loop over a list, a
    tuple or a range stores each item straight into the loop variable
    from the in-line step, and a loop over a string's characters steps
    in line as well, taking each ASCII character from the table of
    single-character strings. Tier 2 leaves a function whose loop
    steps an opaque iterator (a tuple's, a dict's, a view's) to the
    frame JIT unless the loop's own blocks, or the rest of the
    function, do at least three typed operations: its generic step
    costs about 70 instructions an item more than the frame JIT's
    in-line read. (The verdict is the whole function's: a first version
    that looked at the loop alone cost the `deque_ops` fixture 4%,
    whose counted loops lost tier 2 to one short loop at the end.) `x in a_list` of an int, a float or a
    string scans the items without the general comparison, and the
    general equality answers two ints, strings or floats first. A call
    of a `functools.partial` object whose function is a small pure
    function runs the function over the stored and the given arguments
    from the call site, where it went through the general call
    helper's lanes, the instance's unwrapping and the core loop's call.
    A callback whose body returns an argument or a constant (`lambda v:
    v`) is answered at the head of the callback's fast call: it had no
    compiled plan to enter, was declined twice and answered three
    layers down, so an identity callback cost more than one that
    computes. A compiled callback runs `&`, `|`, `^`, `>>` by less than
    the word, and `%` and `//` of a number that isn't negative by a
    positive one in line, and `filter` with such a predicate steps a
    plain sequence and enters the predicate's code directly. Fixed on
    the way: `p.__call__(x)` of a partial object and a subclass's
    `super().__call__(...)` passed the wrong first argument (the native
    `__call__` wasn't a method). Instructions an item in the container,
    before, after and CPython 3.14's: `hasattr(v, "missing")` 634, 320
    (457); `hasattr(v, "y")` 568, 330 (458); of a method 817, 298
    (614); of a class value 792, 298 (468); of a property 3,254, 738
    (835); of a dunder that misses 839, 323 (457); of a slot 748, 347
    (442); `getattr(v, "y")` 585, 338 (468); `getattr(v, "y", None)`
    592, 338 (501); `getattr(v, "missing", None)` 661, 328 (506);
    `getattr(v, "meth")` 1,115, 619 (623); `callable(v)` 376, 264
    (236); `id(v)` 363, 265 (388); `hash(v)` 622, 460 (392); `abs(v)`
    338, 288 (274); `ord(c)` 363, 270 (256); `chr(n)` 362, 310 (267);
    a bare loop over a tuple 143, 95 (99); `for k in d: t += k` 287,
    211 (369); a loop over a string 183, 120 (135); `99 in lst` of 100
    ints 13,714, 1,401 (9,001); `partial(f, 1, 2)(3)` 1,405, 833 (862);
    `map(lambda v: v, xs)` 1,041, 573 (653); `filter(lambda v: v & 1,
    xs)` 1,138, 810 (773). What the sweep left: generators (`list` of a
    generator that delegates with `yield from` is 2.2 times CPython,
    the cost in each generator's creation and retirement), a coroutine
    run to completion (1.7 times), `setattr` with a constant name (870
    against 545), and closures made in a loop (1.4 times).
  - Batch 54 (2026-12-10) took the worst rows of a second sweep, 300
    single operations over strings, bytes, numbers and the standard
    library's small types. A string handed to a native consumer was
    decoded a character at a time into a vector that grew as it went:
    `list(s)`, `tuple(s)`, `sorted(s)` and the others now size the
    vector once and take ASCII characters from the shared
    single-character table (`Object::str_chars`); `set(s)` and
    `frozenset(s)` of short ASCII text place each distinct character
    once, by the hash its string keeps, with no probe for an equal key;
    `max(s)` and `min(s)` with no key scan the bytes or code points
    where they collected character objects and compared them through
    the general comparison; a string's cursor under `map`, `zip` and
    `filter` steps over an ASCII character without the general peek;
    and `ord` of one ASCII character reads its byte. `for b in data`
    over a `bytes` object steps in line in the frame JIT, as lists,
    tuples, ranges and strings do (a new cache kind, `ForIterBytes`,
    tells the site's kind, and the core loop sets it at a site whose
    loop over a byte string it ran to the end; an unsettled site
    doesn't try the lane, whose 30 IR instructions a site grew the
    bodies around other loops enough to cost `deltablue` 11%).
    `str.rfind`, `rindex`, `rpartition` and the bytes
    methods try the needle's first byte's last eight occurrences from
    the end before the windowed forward search, which built a searcher
    and found every match to report the last. `ascii(x)` of a scalar
    or `str` has a leaf half. The decimal text of an int of up to 128
    bits goes through the integer formatter, two digits a step.
    `math.factorial` of up to 20 is a machine product and gathers a
    word of factors per wide multiply past that.
    `timedelta.total_seconds()` is native for spans under 2**53
    microseconds. One conformance fix came with the sweep: `abs`,
    `ascii`, `bin`, `callable`, `chr`, `hash`, `hex`, `id`, `oct`,
    `ord` and `repr` took their first argument and ignored any others
    (`ord("a", 1)` answered 97), and `float(1, 2)` did likewise; each
    now raises `TypeError` as CPython does. Instructions per operation
    in the Linux container, before and after, CPython 3.14 in
    parentheses: `list("hello world")` 2,543, 1,734 (1,553);
    `set(s)` 4,108, 2,083 (2,473); `max(s)` 4,253, 954 (2,305);
    `sorted(s)` 3,760, 2,954 (3,805); `sum(map(ord, s))` 6,242, 5,066
    (3,741); `text.rfind("fox")` of 176 characters 1,078, 385 (593);
    `ascii(s)` 1,748, 930 (914); a loop over ten bytes 2,424, 1,580
    (1,710); `str(10**30)` 1,856, 1,573 (1,392); `math.factorial(10)`
    1,566, 486 (512), of 25 2,694, 1,303 (2,496), of 100 10,097, 2,951
    (9,149); `td.total_seconds()` 7,050, 300 (1,924). What the sweep
    left: `date - date` and timedelta arithmetic (1.4 to 2.2 times
    CPython, spread over a dozen small functions of the pooled
    constructors), `statistics.mean` (1.6 times, a flat profile),
    memoryview slices (1.4 times: the view's clone copies five cells),
    `string.Template.substitute` (1.4 times) and reading a bound
    builtin method off an instance (1.3 times).
  - Batch 55 (2026-12-11) took the slowest rows of a sweep of 115
    operations on text past ASCII (accented Latin, CJK and astral
    characters), whose geometric mean against CPython went from 0.92 to
    0.72. Finding a code point's byte offset walked the text a character
    at a time from the start: `s[i]`, `s[a:b]` and the searches' start
    offsets now walk eight bytes a step (a word's code points are its
    bytes other than continuation bytes, counted with one multiply and
    picked by clearing marks), from the nearer end, and a long string
    keeps a cursor and a mark every 64 code points in a two-entry table
    per thread, so `ulong[-20:]` no longer counts all its characters.
    Tier 2's `len(s)` reads the count the string keeps. `find`, `index`,
    `rfind` and `count` translate offsets the same way and look for a
    needle past ASCII by its own bytes with a vector scan. `s[::-1]`
    reverses the bytes a word at a time and turns each two-byte
    character back round with masks; stepped slices copy in one pass;
    `repr` copies runs of plain bytes found through a byte-class table.
    (Byte-level copies that called a writer once a character were
    slower than the decoding iterators they replaced.) `capitalize`,
    `title`, `swapcase` and `lower` step through the characters once
    with ASCII shortcuts, building a code-point vector only for text
    with a capital sigma, and compiled code answers the `is*`
    predicates of such text with each method's own code-point test.
    Latin-1 text, whose characters past ASCII are two bytes led by
    `0xC2` or `0xC3`, has its own shortcuts: `set(s)`, `hash(s)` and
    `s.encode("latin-1")` read the code points off the UTF-8, and a
    one-character string comes from the shared table. A string's
    cursor steps once per character for `for c in s` (in line in the
    frame JIT for Latin-1 text at a site the core loop marks as a
    string loop at its first step), `enumerate(s)` and `map(ord, s)`,
    which reads the code point without making the character.
    `ascii(s)` writes its escapes' hex digits directly. `json.dumps(s)`
    left compiled code at every call, `json`'s string encoders not
    being on the list of natives that run in place, and its writer now
    copies runs of bytes that need no escape. The core loop marks a
    `bytes` loop's site at its cursor's first step rather than at its
    end, so a long loop compiled during its first pass steps in line too
    (179 to 83 instructions a byte). `reversed(d)` over a dict steps in
    the frame JIT's dict helper; `list(reversed(t))` reverses a
    sole-owned copy in place. Instructions per operation in the Linux
    container, before and after, CPython 3.14 in parentheses:
    `ulong[-20:]` of 1,000 characters 16,961, 832 (770);
    `ulong.find("zz")` 13,267, 363 (4,058); `ulong.index("br", 500)`
    19,343, 1,029 (840); `ulong.count("\u00e9")` 33,254, 5,375
    (3,826); `len(ulong)` in tier 2 795, 41 (399); `u1.find("cr")`
    1,364, 393 (607); `u1.isalpha()` 972, 241 (473); `u1.title()`
    4,645, 2,063 (2,889); `u1.swapcase()` 4,223, 1,931 (2,949);
    `ulong[::-1]` 35,497, 8,614 (10,593); `u1[::-1]` 2,849, 1,250
    (1,097); `repr(u1)` 2,537, 1,240 (1,327); `ascii(u1)` 5,609,
    2,141 (3,006); `json.dumps(u1)` 11,364, 5,010 (4,255);
    `set(u1)` 6,283, 3,559 (3,902); `for _ in u1` 3,510, 2,038
    (2,844); `enumerate(u1)` 8,325, 5,306 (6,002);
    `sum(map(ord, u1))` 8,572, 5,498 (6,520). What the sweep left:
    `u1[7]` and `u1[::2]` (1.6 times: the walk and the helpers around
    it), `unicodedata.category` (1.4), `count` over long text (1.4),
    loops over CJK text (1.3: each character is a new string, as in
    CPython, but built through the general helper) and `re.search`
    over such text (1.3).
  - Batch 56 (2026-12-11) took a sweep of standard library callables
    that CPython serves from C and WeavePy ran as Python functions (322
    of them, listed by a script comparing the two interpreters'
    callables) and the widest gaps among 48 of their common calls. Most
    fixes keep the Python method as the fallback and put a native step in
    front of it for the exact class: `deque.index`, `remove`, `insert`
    and `clear`; `OrderedDict.setdefault`, `__eq__` and `__ne__`; the
    reprs of `date`, `datetime` and `timedelta` and `str(td)`;
    `timezone` equality and hashing, which also join the native
    comparison and hashing lanes `datetime` already had;
    `date.isocalendar()`, which builds its `IsoCalendarDate` directly;
    and `Context.get`, `__getitem__` and `__contains__`, whose `in` is
    answered where the core loop tries native containers. `_operator`
    gained native `index`, `getitem`, `setitem`, `delitem`, `contains`,
    `abs`, `is_none` and `is_not_none`, with fast halves for the
    held-value ones; `math` gained fast halves for `trunc`, `isinf`,
    `log2`, `log10`, `tan` and `atan`; and `unicodedata` reads a
    one-character string's code point directly. `stat.filemode` looks
    each permission triplet up in a table of eight strings (one per
    special bit too) where it walked a table of tuples, `Struct()` keeps
    its half-initialized defaults on the class where a `*args, **kwargs`
    `__new__` stored them, and an `array('u')` or `array('w')` decodes
    its buffer in one step where it joined a generator's characters. An
    instance read of a bound native method (`random = self.random`) is
    answered by the frame JIT's in-line attribute read, a compiled
    getter that returns one of the instance's fields is answered without
    evaluating its body, `int(x)` calls a plain class's `__int__`
    directly, a tuple or list compared with itself stops at the identity
    test, and a memoryview slice of a plain buffer is a subview with no
    cell copies. `chain` over lists and tuples steps its current
    source's cursor in a small frame of the frame JIT's own. Fixes:
    `deque.reverse()` no longer bumps the mutation counter (an
    iterator taken before it raised `RuntimeError`, where CPython's
    carries on), `IsoCalendarDate`'s repr carries the C type's
    `datetime.` prefix, and a half-initialized `Struct` raises CPython's
    message. Instructions per call in the Linux container, before and
    after, CPython 3.14 in parentheses: `d.isocalendar()` 9,011, 1,271
    (1,124); `var in ctx` 3,373, 707 (331); `ctx.get(var)` 2,205, 1,143
    (453); `tz == utc` 4,196, 921 (392); `hash(tz)` 2,157, 900 (529);
    `repr(d)` 12,085, 2,547 (3,285); `repr(dt)` 10,830, 2,838 (4,739);
    `str(td)` 9,389, 3,228 (3,996); `repr(td)` 7,706, 2,583 (4,447);
    `stat.filemode(m)` 12,795, 2,215 (733); `struct.Struct("<i")`
    6,689, 2,375 (1,495); `uarr.tounicode()` 35,192, 3,653 (713);
    `dq.index(x)` 2,766, 1,165 (873);
    `dq.insert(5, 1); dq.remove(1)` 4,410, 2,618 (1,695);
    `od.setdefault(3, 0)` 1,599, 929 (573); `od == od2` 8,470, 5,947
    (1,816); `operator.index(5)` 777, 358 (370); `math.trunc(x)` 540,
    440 (418); `unicodedata.category(c)` 842, 562 (633);
    `random = self.random` 2,311, 937 (921); `rng.gauss()` 3,569,
    2,459 (2,922); `mv[5:20].tobytes()` 2,066, 1,932 (1,275);
    `s.split(",")` 1,591, 1,499 (1,315); a `chain` over two lists of
    500 items 184 to 143 instructions an item (103). What the sweep
    left: `od == od2` (3.3 times: an `OrderedDict` instance compares
    through the general instance path), small `chain`s (2.0: building
    the adapter and its end), a loop over an `array` (2.3: its iterator
    is a Python class whose step is a native lane), `ctx.run` (2.0) and
    `int(fraction)` (3.5: `__int__` runs as an interpreted callback).
  - Batch 57 (2026-12-11) took the widest gaps left by a second sweep
    of 46 standard library calls. `array`'s orderings and `buffer_info()`
    are native for numeric arrays, an ordering scanning the buffers a
    word at a time for the first differing item, and a comparison of two
    instances of one class whose method is a builtin with a pure fast
    half calls that half directly. The reprs of `defaultdict`, `partial`
    and `count` and `defaultdict.copy()` are native, each repr keeping a
    per-thread guard as CPython's `Py_ReprEnter` does (`...` for a
    factory or argument that reaches back into the object), and
    `_core_state`, which the `itertools` classes' reprs, copies and
    reductions call, runs in place from compiled code. `NewType`'s
    `__call__` is a native identity, as CPython's `_idfunc` is, and a
    class whose `__call__` is a builtin function swaps the builtin in
    at the call site. A `for` loop keeps a `tee` branch as its own
    iterator and steps its native core where the loop's instance step
    walked six other lanes first, and the `pickle` lanes read their
    instances' attributes by remembered position. Fixes: a builtin
    function stored as a special method (`__call__ = len`,
    `__getitem__ = len`) is called with the protocol's arguments alone,
    as CPython calls a builtin that isn't a descriptor, where WeavePy
    passed the instance first; `dict.__repr__(d)`, `list.__repr__` and
    `tuple.__repr__` let an item's failing `__repr__` raise, where they
    wrote `<X object>` in its place (a `defaultdict` holding such an
    item reprs as CPython's does); and `count`'s repr names a
    subclass and takes a `True` or int-subclass step of 1 as the
    default. Instructions per call in the Linux container, before and
    after, CPython 3.14 in parentheses: `a < a` of 20 ints 6,786, 3,173
    (563); `a.buffer_info()` 6,763, 717 (637); `repr(dd)` 13,997, 6,032
    (5,801); `dd.copy()` 4,430, 2,575 (2,493); `UserId(5)` 1,613, 681
    (722); `repr(partial(max, 1, key=abs))` 20,436, 6,921 (5,302);
    `repr(itertools.count(5))` 10,196, 4,822 (2,747); `pickle.Unpickler(f)`
    23,963, 21,234 (9,856); `pickle.Pickler(f)` 27,491, 25,564 (15,166);
    a loop over a `tee` branch of 20 items 29,373, 20,025 (4,603). A
    third sweep of 71 calls across `uuid`, `ipaddress`, `pathlib`,
    `fractions`, `dataclasses`, `enum`, `statistics`, `inspect` and
    others reads 0.91 times CPython's instructions at the geometric
    mean. What it left: `inspect.signature` (1.4 times: generator
    expressions in `Signature.__init__` leave compiled code at each
    yield), `statistics.mean` (1.7: `groupby` and a mapped Python
    callback per item), `UUID.hex` (1.9: two property frames), and
    `tee()` itself (3.8: the branches, their shared buffer and its
    registry are built as instances). WeavePy still keeps 3.13's
    deprecated copying and pickling of `itertools` objects, which
    CPython 3.14 removed.
  - Batch 58 (2026-12-11) came from two more sweeps: 46 generator and
    standard library calls at steady state, and 60 class and library
    idioms (enums, dataclasses, `total_ordering`, `super()` chains,
    `logging`, `copy`, `json`, `random`, `itertools`, `datetime` and
    `OrderedDict`), which read 0.85 times CPython's instructions at the
    geometric mean with no exits from compiled code (an eleven-case
    `OrderedDict` follow-up found one, below). A property
    read in a generator expression that native code steps (`sum(o.v for
    o in objs)`) tries the site's pure leaf getter first, where it walked
    the slot, polymorphic and bound-method lanes that can't answer a
    property, and a site that has run such a getter goes to it from the
    fast helpers. A wide int's methods (`self.int.to_bytes(16)`,
    `.bit_length()`) join the leaf plans' builtin method calls, so
    property getters that call them (all of `uuid.UUID`'s) are pure
    leaves rather than compiled calls. `del od[key]` of an `OrderedDict`
    has a leaf half that compiled code and the core loop call, where
    every deletion left compiled code; `OrderedDict.copy()` of the exact
    class clones both of its tables natively; `OrderedDict(a=1, b=2)`
    stores its keywords without a second Python frame; and an
    `OrderedDict` view's native iterator is remembered for the class
    version, where `list(od.items())` looked it up twice a call.
    Instructions per call in the Linux container, before and after,
    CPython 3.14 in parentheses: `sum(o.v for o in objs)` of 20 slotted
    instances 22,409, 14,509 (12,743); `dict((o.v, o) for o in objs)`
    32,655, 24,809 (22,995); `u.hex` of a `uuid.UUID` 3,697, 1,718
    (1,955); a getter returning `self.int.bit_length()` of a 128-bit
    int 1,615, 550 (598); `od['c'] = 3; del od['c']` 3,917, 2,008
    (1,394); `od.copy()` 4,887, 3,404 (1,851); `OrderedDict(a=1, b=2)`
    7,574, 6,163 (4,073); `list(od.items())` 4,946, 4,576 (2,521).
    `str(u)` of a `UUID` moves from 7,181 to 7,354 (5,617): its
    `__str__` now runs as a leaf whose slices cost a little more than
    the compiled body's. What the sweeps left: a `for` loop over a
    generator expression (about 2 times: each item resumes the
    generator through `gen_native_next`, about 280 instructions),
    `itertools.starmap`, `groupby` and `permutations` over a few items
    (1.4 to 1.9: building the adapter and its list), `OrderedDict()`
    (1.9: an instance with a payload and a separate order table), and
    `wr()` of a weakref (1.5).
  - Batch 59 (2026-12-11) came from sweeps of adapter drains, regular
    expression results, user-defined comparison dunders and class and
    function creation. `list(starmap(f, pairs))` over a builtin with a
    pure fast half calls that half on each pair's tuple in the drain,
    where every item made a call through the general path, and a
    `map` drain over a list or tuple sizes its output from the source's
    remaining items. `collect_iterable` tries a lazy adapter before the
    instance probes (array, deque and element items), which only an
    instance can answer. `bool(x)` of a temporary instance, the last
    reference to it, asks the leaf truth test in compiled code, where
    it built the call; the instance is released before the next
    statement, as CPython's is. A subscript of an instance whose site
    has a cached native subscript (`m[0]` of a regular expression
    match) is answered in `h_subscr_ref` without the full helper. A
    leaf plan's `isinstance(o, C)` of an exact instance of `C` is
    `True` before the call's argument copies (an `__eq__` that tests
    `isinstance(o, K) and self.v == o.v`, which `list.index` and `in`
    call for each item). A compiled read of a class attribute whose
    class has a metaclass (every `Enum`) remembers, for the metaclass's
    version, that the metaclass reads the site's name as `type` does,
    where each first read of a new class repeated three lookups of the
    metaclass's MRO. A function's slot stores (`update_wrapper`'s six
    per decoration) use interned keys with their hashes kept, and a
    function's planted slots have room for the three a decorator adds.
    Instructions in the container, before, after (CPython 3.14):
    `list(map(abs, l3))` 3,828, 3,646 (2,374); `list(starmap(add,
    pairs))` 4,972, 4,117 (2,517); `list(reversed(l3))` 2,716, 2,604
    (2,022); `bool(O())` 2,490, 1,423 (1,025); `bool(P_WORD.match("abc"))`
    3,606, 2,503 (2,209); `m[2]` of a match 1,053, 883 (619);
    `objs.index(K(7))` of ten instances 11,338, 10,674 (7,527); `K(4) in
    objs` 8,810, 8,146 (7,169); defining a three-member `Enum` 596,492,
    568,350 (334,593); `@functools.wraps(g) def f(*a)` 22,486, 21,067
    (13,006). The regular expression engine stays ahead of CPython
    (`search` 0.51 times, `findall` 0.53 to 0.66). What the sweeps
    left: `heapq` and `bisect` over instances with `__lt__` (1.5 to 2.1:
    about 1,130 instructions a comparison, CPython 700, through
    `dispatch_compare_op` and a leaf's field reads), an `lru_cache`
    decoration (2.6: the Python `_lru_cache_wrapper` builds its
    closures and lock), a function with annotations (2.4: two functions
    and the `__annotate__` qualified name), `Enum` and `Protocol` class
    creation (1.6 to 1.7, a flat profile of first reads at sites whose
    caches a new class misses), and `for` loops over generators (1.2 to
    1.7).
  - Batch 60 (2026-12-12) took comparisons of instances in native
    algorithms and exception idioms from two more sweeps. `heapq`'s and
    `bisect`'s comparisons, `list.index`, `count`, `in` and `remove`, and
    a sort's tuple items try a plain instance's pure-leaf `__lt__` or
    `__eq__` directly (`leaf_compare_dunder`), ahead of the comparison's
    layers that test for natives. Two exact tuples that native code can't
    compare go item by item as CPython's `tuplerichcompare` does, where
    they took the general protocol, which copied both tuples. Three
    divergences from CPython went with it: two tuples of different
    lengths answered `==` without calling the first items' `__eq__`
    (only lists answer before looking at an item); `(x,) < (y,)`
    answered a `bool` where it returns what `x.__lt__(y)` returned; and
    the protocol's tuple path compared identical items with `__eq__`,
    which `PyObject_RichCompareBool` takes as equal. A read of an
    exception's pseudo-slot (`ValueError(...).args`, `e.args` of a caught
    one) tries the slot the site found for the class's version first, in
    the stack and local slow paths, where a dozen lanes for other
    instances came before it. Instructions in the container, before,
    after (CPython 3.14): `heapq.nsmallest(3, ps)` of 20 slotted instances
    91,935, 77,433 (42,735); `heapq.heapify` 33,835, 32,215 (21,080);
    `min(pairs)` of 20 `(instance, int)` pairs 70,006, 47,651 (26,708);
    `max` of 20 `(instance, str)` pairs 68,521, 45,670 (33,691); `pair in
    pairs` 14,263, 8,820 (4,380); `pairs.index(pair)` 24,469, 14,671
    (7,726); `sorted(pairs)` 109,569, 97,700 (80,195); `objs.count(o)`
    24,016, 23,196 (18,106); `bisect` and `insort` over instances 1.53
    and 1.47 times CPython to 1.45 and 1.41; `ValueError("abc", 1).args`
    1,951, 1,623 (1,050); `raise E(n)` in a callee caught `as e` with
    `e.args` read 6,124, 5,900 (3,202). What the sweeps left: raising and
    catching (1.5 to 2.3 times: a raise through a frame is about 1,100
    instructions a level, spread over unwinding, traceback entries and
    their release), creating an exception (about 450 instructions to
    build one and as many to release it, against CPython's 600 for
    both), a compiled `a == b` of two tuples holding instances (3.4:
    failing native probes before the item comparison), generator
    resumption (`gen_native_next` about 277 instructions a resume, its
    state set up field by field), and `try: d.attr except AttributeError`
    on a builtin (1.5: the miss tries every lane and formats its message).
  - Batch 61 (2026-12-12) came from `tools/pybench`'s workloads measured
    by instructions at steady state in the container (one call against
    three, at a quarter of each workload's size), and from more sweeps.
    The workloads already ran at 0.60 to 1.16 times CPython's
    instructions, but chaos ran at 1.23: its `Spline.__call__` is too
    large for one compile (4,947 IR instructions of its own), so it
    compiles in chunks, and the cut fell on the `STORE_FAST` that its
    nested loop's `FOR_ITER` fuses. The fused path goes on past the store,
    in the middle of the other chunk's first block, which only the core
    loop can enter, so every inner iteration ran interpreted (39% of the
    workload in `leaf_burst`). `chunk_ranges` no longer cuts between a
    `FOR_ITER` and the store it fuses; chaos went from 361M to 217M
    instructions a call (CPython 295M), its first call from 882M to 590M,
    and raytrace's `Scene.trace`, cut the same way, from 36.3M to 32.6M
    (CPython 42.2M). Besides that: a store-only `__init__` with
    keyword-only parameters left at their defaults (`def __init__(self,
    x, y=0, *, z=None)`) builds its instance without a frame, as one
    without them did; `range(obj)` asks a pure-leaf `__index__` in place
    and the general `range()` keeps bounds that `__index__` answers as
    machine ints out of big ints; `min` and `max` of plain instances (two
    arguments or a sequence) compare with the class's pure-leaf ordering
    method; and an in-place operator on a `Decimal`, `datetime`, `date`
    or `timedelta` (whose sealed classes define no in-place method) takes
    the native binary operation in `dispatch_inplace_op` and in tier 2's
    pure-result helper, where tier 2's `s += d` went through the general
    in-place dispatch. Instructions in the container, before, after
    (CPython 3.14): `B(i)` with a positional and a keyword-only default
    2,595, 1,386 (1,868); `range(obj)` 3,101, 1,129 (1,006);
    `list(range(obj))` 3,909, 1,934 (2,105); `min(a, b)` of two instances
    1,973, 1,039 (1,144); `max(a, b)` 2,153, 1,182 (1,721); `s += r` of
    Decimals in a tier-2 loop 2,320, 1,651 (1,260). What the workloads
    left: coroutines 1.16 (an `await` of a custom awaitable costs two
    generator resumes, about 300 instructions each), decimal_telco 1.16
    (`Decimal` multiplication 1.44 and `str` 1.41, spread over the native
    arithmetic), logging_mix 1.12, async_tree and exceptions 1.09; and
    from the sweeps, unpacking an object whose `__iter__` is a generator
    (2.6: the generator's creation and three resumes), `sum` and `reduce`
    over instances with a Python `__add__` (1.8: the native-to-Python
    call's layers), and `[[x] for x in L]` (1.47: a fresh list's two
    allocations and its deferred tracking).
  - Batch 62 (2026-12-12) took up what batch 61's sweeps left. Unpacking
    a generator (`a, b = pair()`, or an object whose `__iter__` is a
    generator function) steps the generator natively in compiled code,
    where `h_unpack_ref` declined and the core loop made a list first;
    too few or too many items still raise as before, and a generator that
    stops early hands its items to the general path. A leaf plan's call of
    a plain class (`V(self.x + o.x)` in an `__add__`) builds the instance
    with `store_init_call`, so such methods are pure leaves and `sum` and
    `functools.reduce` over them call them directly; `sum` over a
    generator drains it natively before its general loop; and
    `dispatch_binary_op` skips the probes for native payloads when
    neither operand is an instance with one. `sorted(xs,
    key=attrgetter(name))` over instances whose attribute lives in a
    split dictionary reads it by the position the first item found, once
    per class. A short line splits by one character through a mask of its
    separators read eight bytes at a time, where it scanned each byte
    twice, and `str.strip` keeps its character set in two words, where it
    zeroed and copied a table of 128 flags each call. A bare `raise` in
    compiled code re-raises the handled exception in `h_raise`, as the
    core loop's arm does (its traceback kept and its chaining untouched),
    where every one left compiled code. Instructions in the container,
    before, after (CPython 3.14): `a, b = pair(1, 2)` 4,884, 2,862
    (1,546); `a, b = p` with a generator `__iter__` 4,693, 2,584 (1,824);
    `sum(vs, V(0))` of ten slotted instances with a Python `__add__`
    31,162, 25,488 (16,755); `sum(vs)` with `__radd__` 29,692, 24,392
    (15,836); `reduce(add, ws)` 30,357, 25,602 (18,804); `sorted(ps,
    key=attrgetter("x"))` of ten dataclass instances 5,630, 4,426
    (4,838); `[w.strip() for w in line.split(",")]` of a 30-character
    line 3,575, 3,284 (2,945); a bare `raise` caught a level up 4,542,
    4,097 (2,264). What's left: raising inside an `except` clause (`except
    KeyError: raise AttributeError(n) from None`, the usual `__getattr__`
    translation) runs at 2.0 to 2.2 times CPython's instructions, spread
    over the catch path's helpers (traceback entries, the handler lookup,
    the tail slots' stores and the caught exceptions' release, 100 to 350
    each); an `await` of a custom awaitable at 1.58 (its generator's
    creation 668, two steps of about 313 each and its retirement 470);
    and `str.splitlines` of a short string at 1.19.
  - Batch 63 (2026-12-12) came from stdlib, class and data-processing
    sweeps. `csv.reader` gets an `iter_step` lane, so a list or loop of
    its rows steps natively; over a `StringIO` it prepares the text plan
    once and finds the end in place, where each row went through the
    general `__next__`. `list(obj)` of an instance whose class defines no
    `__len__` or `__length_hint__` and whose `__iter__` is a generator
    function makes the generator and drains it before the instance
    probes (the length hint, the mapping-view and `keys` tests).
    `min` and `max` with a getter key (`itemgetter(1)`, `attrgetter("x")`
    or `lambda kv: kv[1]`) take all the keys natively when each is an
    exact number or string, and over a dict's items view with an index
    key they compare the entries in place, building only the winner's
    pair. `list(g)` of a `groupby` group whose items up to the group's
    end are all exact `int`s or all exact `str`s is a pure constructor
    call, the group drained whole (the check reads only the group's own
    items, so a long source's many groups stay linear), and the native
    drain ends at the source's end. A named tuple's field read off the
    stack tries the site's field stamp first, as a local's read does,
    where nine other lanes went ahead of it. `str.format(**m)` and
    `format_map` look a bare field name up by its bytes, with no key
    built, and write a `str` or machine `int` value straight in.
    Instructions in the container, before, after (CPython 3.14):
    `list(csv.reader(io.StringIO(text)))` of three lines 26,875, 11,713
    (12,009); `list(lst)` of a three-node linked list with a generator
    `__iter__` 5,162, 4,775 (3,262); `max(d.items(),
    key=itemgetter(1))` of eight entries 5,625, 3,110 (4,289), with
    `key=lambda kv: kv[1]` 6,656, 3,813 (7,774); `[(k, len(list(g)))
    for k, g in groupby(l)]` of six ints 14,440, 12,191 (8,196); `nt.b`
    of a global named tuple 473, 393 (383); `"{name} is {age} in
    {city}".format(**row)` 7,929, 6,107 (5,506). What's left:
    `list(map(list, zip(*m)))` of a 4-by-4 matrix at 1.74 (each `zip`
    step reads four cursors through `seq_cursors_fill`, about 300
    instructions, and the rows go through `list(tuple)` calls);
    `list(permutations([1, 2, 3]))` at 1.41 and `list(zip_longest(a, b))`
    of short lists at 1.77, both spread over construction, steps and
    tuple churn; `operator.methodcaller("upper")(s)` at 1.40 (the method
    is resolved by name on every call, about 600 instructions);
    `isinstance(x, typing.Hashable)` at 1.42 (the alias's Python
    `__instancecheck__`); and `copy.deepcopy` of a dataclass at 1.21,
    spread over the module's Python code.
  - Batch 128 (2026-12-20) is about recursive generators, a walk of a tree
    by a generator that relays its children's items. A native generator
    step may run another's from inside its own only eight deep; a deeper
    step left the walk to the general loop at every level past the eighth,
    so a walk of a 1,023-node tree, eleven levels of generators, took 6.7
    times CPython's instructions where a walk of 511 nodes took 1.5. Steps
    now nest up to 96 deep, the thread's stack measured at every eighth
    level past the eighth, and a relay loop (`for x in inner: yield x`)
    met inside another's step walks the relay levels below it in one loop,
    as it does at the top of a chain. A walk of 1,023 nodes whose relays
    change each item takes 6.20 million instructions where it took 31.74
    million (CPython's 4.72), and one of 4,095 nodes 27.6 million where it
    took 62.2 (21.7).
  - A code object's side tables (the field slots and stamps the frame JIT
    reads when it compiles) were made only once its sites had missed as
    often as it has instructions. A generator body whose steps mostly run
    natively could compile before then, so its reads of a `__slots__`
    member, which the interpreter's own cache answered, compiled to the
    helper's slow lane, some 210 instructions a read against 20. The
    tables are made half way to the compile, so the runs left before it
    leave that evidence: a plain relay walk of 1,023 nodes takes 6.33
    million instructions where it took 6.89 million (3.31).
  - Batch 127 (2026-12-20) starts from a sweep of 72 whole programs against
    CPython 3.14 (instructions with synchronous compiles, geometric mean
    0.852). In `aes_like`, tier 2 compiles a short inner loop of each round
    and leaves the outer loop interpreted; the frame JIT asked whether tier
    2's loops were outrunning the interpreting only after 16 triggers had
    left the code to tier 2, so the outer loop ran interpreted for half the
    program. It now asks from a loop's first trigger once tier 2 holds code,
    and takes the code after four triggers in a row: `aes_like` takes 381
    million instructions where it took 448 million (CPython's 436).
  - `functools.update_wrapper` with the default attribute lists runs its
    native half for a plain function wrapping anything, where only a
    function wrapping a function took it: `functools.wraps` of a bound
    builtin takes 27,597 instructions where it took 36,831 (21,435), and a
    round of `NamedTemporaryFile` and a write 138,088 where it took 147,031
    (111,877). The battery's `tempfile_use` takes 5 percent fewer
    instructions in the container.
  - `hasattr` and `getattr` with a default over a `__getattr__` hook that
    raises `AttributeError` from an `except KeyError:` clause drop the error
    where the hook returns, as they do a hook's plain raise, when nothing
    else holds the errors of its chain or their traceback entries; the miss
    went out through a departed frame and a traceback built for the probe to
    drop (9,260 instructions where it took 9,639; CPython's 5,200).
  - `d.setdefault(k, v)` in compiled code takes the in-line kernel lane
    `d.get` has. `setdefault` with a third argument raises `TypeError`, as
    CPython's does, where it ignored the argument.
  - The memo of keyword bindings for calls of native functions is two-way:
    direct-mapped by the address of the call's names tuple, it let two sites
    whose tuples collided evict each other on every call, which in one build
    made `base64`'s `b2a_base64(s, newline=False)` and `a2b_base64(s,
    strict_mode=...)` plan their bindings afresh (the battery's
    `struct_base64_binascii` 2 percent more instructions).
  - Batch 126 (2026-12-20) is about `tempfile`. The `os` module lacked
    `O_TMPFILE` and the platform's other rarer open flags (`O_PATH`,
    `O_NOATIME`, `O_DSYNC` and the rest on Linux; `O_EXLOCK`,
    `O_SYMLINK` and the rest on macOS), so on Linux
    `tempfile.TemporaryFile` made a named file and unlinked it where
    CPython opens an anonymous one: a round of `TemporaryFile`, a write,
    a seek and a read takes 39,521 instructions in the container where
    it took 70,378 (CPython 3.14's 37,267), with three fewer system
    calls.
  - `NamedTemporaryFile`'s wrapper hands out each file method wrapped by
    `functools.wraps`, which reads the method's `__module__`, `__name__`,
    `__qualname__` and `__doc__` and probes names builtins lack. A bound
    builtin's `__self__`, `__func__`, `__name__`, `__module__` and
    `__doc__` are read in place by `getattr`, where each went through
    the general call and read (`getattr(m, "__self__")` 472 instructions
    where it took 1,872, CPython's 502). Its `__doc__` searched the
    docstring table with a key formatted for each class on the
    receiver's MRO; the table is indexed by class now (2,301
    instructions where it took 7,198, CPython's 1,083). A miss of
    `__annotate__`, `__type_params__`, `__wrapped__`, `__dict__` or
    `__annotations__` doesn't read the builtin underneath, which built
    an `AttributeError` only to drop it, and with a default it takes the
    in-place lane, as a function's `__dict__` does. `functools.wraps` of
    a bound builtin takes 36,845 instructions where it took 56,453
    (21,435), and a round of `NamedTemporaryFile` and a write 147,072
    where it took 171,223 (111,930).
  - A `for` loop over `itertools.repeat` steps it in place, where each
    item went through the adapters' general lanes: eight items of
    `repeat(None, 8)` take 2,557 instructions where they took 5,647
    (2,266). `random.choices` loops that way, and `tempfile`'s name
    generator calls it.
  - `os.read` no longer zeroes its buffer before the read fills it:
    `subprocess` reads its error pipe with a 50,000-byte request that
    usually returns nothing, so each child process cleared 50 KB.
    `subprocess.run(["/bin/true"])` takes 146,046 instructions where it
    took 203,481 (63,622), most of the difference the clearing, which
    the instruction counter counts a byte at a time.
  - The battery's `tempfile_use` case takes 15 percent fewer
    instructions in the container.
  - Batch 125 (2026-12-20) trims what the frame JIT compiles for a
    generator. A function the JIT compiles after a call leaves out the
    blocks its runs never took, and compiles them later if they turn
    hot. A generator's or a coroutine's body that a loop made hot was
    compiled whole, since the code outside the loop may just not have
    been reached yet. Now the blocks inside the hot loop that its many
    runs never took are left out: `os.walk`'s error and bottom-up paths,
    a fifth of its IR (5,622 IR instructions to 4,447). The code
    outside the loop still compiles whole. The battery's
    `os_listdir_walk` case takes 3.7 percent fewer instructions in the
    container and `threading_queue_ops` 3.8 percent.
  - `str % args` with a big int among the arguments (`'%032x' % n` of
    a 128-bit `n`) stays in compiled code's in-place lane for `%`,
    where the lane left for the general handler: 1,558 instructions
    where it took 3,996 (CPython 3.14's 1,915).
  - The code generator places each call signature's arguments once a
    function, where it placed them again for every call: the replay
    test's 808 saved functions take 4,447.3 million instructions a
    round where they took 4,453.5 million, with the same machine code.
  - Batch 124 (2026-12-20) goes on with the regular expression
    matcher's alternations. Before it enters an alternative, the matcher
    checks the conditions the alternative needs where it would start: a
    character, a one-character lookahead, a one-character lookbehind.
    Each was tested in turn, through the assertion's table and its
    list of tests. An alternative whose conditions are all of those
    kinds now has a gate, worked out when the pattern compiles: one
    table for the character at the position and one for the character
    before it, with the verdicts at the end and the beginning of the
    string (a `\Z` in a lookahead is one of those). A `BRANCH` whose
    alternatives all have gates keeps them in one list, and the
    check reads the list. A character past Latin-1, or a condition of
    any other kind, takes the old walk. Debug builds check each verdict
    against the walk. `textwrap`'s word splitter splits a word in 4,574
    instructions where it took 6,552 (CPython 3.14's 5,886);
    `textwrap.fill` takes 6,951 a word where it took 8,934 (9,482); and
    the battery's `textwrap_string_template` case takes 1,155 million
    instructions in the container where it took 1,454 million (1,439).
  - A failed system call whose errno isn't one of the five common file
    errors (`ENOTTY` from `os.get_terminal_size` on a pipe, `EBADF`,
    `ESPIPE`, `ENOTEMPTY`) builds its `OSError` as those do, with the
    message kept per errno, where it formatted the message through
    Rust's error type, stripped its suffix and stored the fields one at
    a time. `ESRCH` raises `ProcessLookupError`, as PEP 3151 maps it,
    where it raised a plain `OSError`. A failing
    `os.get_terminal_size` takes 2,691 instructions where it took 9,210
    (6,222), and `shutil.get_terminal_size()`, which `argparse` calls
    for each formatter, 32,074 where it took 40,945 (24,405).
  - Batch 123 (2026-12-20) is about regular expressions and new lists.
    `fnmatch` turns `*.py` into `(?s:.*\.py)\Z`, which the matcher ran
    as written: the repeat took the whole name and gave it back a
    character at a time until the suffix fit. A pattern that is a
    literal, any text and a literal at the end of the string, with no
    group, now matches as a test of the subject's two ends, in every
    mode but a search with a prefix. In instructions in the container,
    with CPython 3.14 in parentheses: `fnmatch.filter` of eight names
    1,868 to 1,225 (2,075); a `test*.py` match 229 to 165 a name
    (194); the battery's `glob_fnmatch` case 17 percent fewer.
  - A lookaround that tests one character, or an alternation of such
    tests, keeps a table of the Latin-1 characters that pass it, worked
    out when the pattern compiles, where each test was tried in turn;
    and whether a `BRANCH` needs one of its alternatives to start is
    worked out then too, where each repeat before one walked the
    alternatives again. `textwrap`'s word splitter, which asserts at
    every character, splits a word in 6,552 instructions where it took
    7,483 (5,886), and `textwrap.fill` of a 400-word text takes 8,934 a
    word where it took 9,812 (9,482).
  - The lists a slice, a concatenation, a repetition, `list()`,
    `sorted()`, `list.copy()` and `re.findall` build are born in the
    allocation of one of the last two deferred lists that died, as a
    list literal is, where each freed one and allocated another and
    swapped their deferrals: a loop's `xs + xs` of eight `int`s 1,056
    to 921 (855), `sorted(xs)` 1,806 to 1,694 (2,013), `xs.copy()` 823
    to 701 (677), `list(t)` 776 to 651 (914).
  - Batch 122 (2026-12-20) finishes the code generator's share and
    takes on hexadecimal text. The folding pass, which rebuilt each
    block's instruction list in a new vector and swapped the two, kept
    one scratch vector for the whole function, where every second
    block's list grew from empty; and an edge's parameter moves are
    planned over the target's own table and a reused move list, where
    each edge cloned the table and built the list afresh. The machine
    code is byte for byte the same, and the replay test's 808 saved
    functions take 1.1 percent fewer instructions (2,074.8 to 2,051.9
    million a round).
  - `'%x'` and `'%X'` with at most a zero flag, a width and a
    precision render in the plain `%` engine, the digits written
    straight from the value's 64-bit words; they built a format spec
    and ran the `format` machinery, and a big `int` went through the
    bignum's general radix conversion, which kept a buffer of digits
    and copied it. `format()` of a big `int` takes the builtin's in-place
    lane, where it took the full call. In instructions in the
    container, with CPython 3.14 in parentheses: `'%02x' % 200` 2,851
    to 1,053 (1,235); `'%032x' % n` of a 128-bit `n` 3,735 to 1,453
    (1,703); `format(n, 'x')` 3,174 to 1,601 (1,719); `f'{n:032x}'`
    3,317 to 2,367 (2,154). And `list.pop()` of the last item, with or
    without an index, takes it off without `remove`'s shift: a loop's
    `pop(-1)` and `pop(0)` pair 614 to 544 (1,194).
  - Batch 121 (2026-12-20) is about what the frame JIT costs before its
    code runs. Lowering, which turns a function's bytecode into the
    code generator's IR on the main thread, spent two thirds of its
    time in the IR builder: each instruction took about 200 machine
    instructions, through a general append that copied its arguments
    with a call to `memcpy`, looped over its results and then looked
    the result up again, and each indirect call built two vectors. An
    instruction with at most one result now appends in line, its
    argument count fixed, and hands its result straight back. Lowering
    also reserved room for 18 IR instructions and 4 blocks a bytecode,
    and a third of the functions need more (a quarter take 19 to 34
    instructions, a tenth 6 or more blocks), so their tables doubled,
    copying every instruction; it reserves 28 and 7, and room no
    instruction takes is never touched. The IR is unchanged (dumps of
    `difflib` and `email` runs match line for line), and lowering runs
    27 percent fewer instructions: 15.3 to 11.2 million over 100 rounds
    of `difflib`'s `unified_diff` and `SequenceMatcher`.
  - A generator's fast step builds its call site's type in place when
    the constructor runs no code and looks at nothing (the `range(n)` a
    body's loop starts with), where it listed the frame first in case
    the callee looked. And a `FOR_ITER` that only the core loop has run
    over a list, tuple, set, `enumerate` or `reversed` iterator settles
    its inline cache, which it had left empty: the frame JIT reads an
    empty cache as a block that never ran. In instructions in the
    container, with CPython 3.14 in parentheses: a `for` over a
    generator whose `range` is empty 2,677 to 2,550 (1,596), of three
    items 3,614 to 3,489 (2,311); `dict(zip("abc", gen(3)))` 8,442 to
    8,337 (5,311).
  - Whole runs with the frame JIT compiling synchronously: 100 rounds of
    `difflib` 2.6 percent fewer instructions, `configparser` 0.8,
    `pathlib` and `inspect` 0.2; the battery's
    `context_managers_generators` 0.8 percent and `email_html_ops` 0.6.
    Short runs also lower more than these show, since without the
    synchronous switch the worker's idle-time compiles (lowered on the
    main thread too) took 300 rounds of `pathlib` from 3,504 IR
    instructions to 15,909.
  - Batch 120 (2026-12-19) is about making instances again from the
    ones that died. An exception instance goes to the per-thread
    instance pool with its storage, and the next exception of a class
    with no attributes of its own fills that storage's `args` in place,
    where the storage was freed and laid out again for every
    exception. `BaseException.__init__`, which a subclass's
    `super().__init__(*args, **kw)` reaches, has a leaf half: it stores
    the instance's fields and runs no code. And the pool holds 1,024
    instances where it held 128: the second tier pins every call result
    an activation stores in a local and releases them together, up to
    512 at a time, so at 128 most of each batch was freed and the next
    constructions allocated afresh. In instructions in the container,
    with CPython 3.14 in parentheses: `E1("m")` of a plain subclass
    1,828 to 1,608 (1,027); a subclass whose `__init__` chains with
    `*args, **kw` 4,602 to 3,865 (3,608), with `(msg)` 3,257 to 2,920
    (3,053); `raise E2("m")` caught at once 3,676 to 3,334 (3,914); a
    loop that stores `Sl(i, i)` of a `__slots__` class 1,627 to 1,464
    (1,226), of a `dataclass(slots=True)` 1,613 to 1,465 (1,226), of a
    class whose `__init__` stores one constant 1,437 to 1,316 (1,192).
    With the frame JIT compiling synchronously, the battery's
    `exceptions_ops` fell 1.4 percent (1.3 on the Mac, whose battery
    geometric mean fell 0.5); the larger pool cost
    `context_managers_generators` 0.3 percent in the allocator's slow
    path, and the fixtures' peak memory is unchanged.
  - Batch 119 (2026-12-19) is about building `list` and `dict`
    subclasses, which `email`'s header parser does for every token
    (`class TokenList(list)` with an `__init__` that calls
    `super().__init__(*args, **kw)`). A `list` subclass with no
    constructor of its own, called with one iterable, gets its items in
    one step, where an empty payload was made and `list.__init__` then
    ran through a bound call that cleared and refilled it.
    `list.__init__` and `dict.__init__` have leaf halves for the calls
    that run no code (no source, or an exact list or tuple), so
    `super().__init__(*args, **kw)` no longer goes through the
    builtin's full call. A `super()` site in compiled code caches a
    native method that binds its receiver, as it cached a Python
    function. A store-only `__init__` (`self.tag = tag; self.notes =
    []`) builds a `list` or `dict` subclass's instance as it builds a
    plain class's, with the stores in place and no frame.
  - Two divergences are fixed. The `super()` site cache bound the
    instance where a class method found along the MRO binds the class,
    so `super().make()` of a `@classmethod` returned the wrong value
    once its caller was compiled. And `list.__init__(xs, xs)` kept the
    items, where CPython empties the list before it reads the source.
  - Measured in the container (instructions, CPython 3.14 in
    parentheses): `T(xs)` of a plain `list` subclass 5,402 to 4,013
    (1,627); email's `Phrase()` 5,114 to 4,409 (2,890), `Phrase(xs)`
    6,424 to 5,609 (3,786); a `dict` subclass with the same
    `__init__` 4,957 to 4,216 (2,865); a `list` subclass with a
    store-only `__init__` 2,808 to 2,144 (1,494). On the Mac, the
    battery's `email_html_ops` fell 1.2 percent and its geometric mean
    0.2 percent.
  - Batch 118 (2026-12-19) is about the second tier's calls of
    `isinstance` and the cost of a compile. Tier 2 called
    `isinstance(x, C)` through its dynamic call helper, which staged
    the arguments, looked the builtin's lane up and pinned the result:
    530 instructions a call where the frame JIT's in-line check takes
    280. The helper now answers it off the borrowed operands when no
    Python code decides it (the check the frame JIT makes, now shared),
    and leaves a metaclass `__instancecheck__` or a `__class__`
    property to the full call.
  - The code generator, which the frame JIT and tier 2 share, costs
    2,400 instructions an IR instruction and 8 to 11 percent of the
    battery's worst cases (`argparse_ops`, `email_html_ops`,
    `difflib_ops`). A new test, `replay` in
    `crates/weavepy-codegen/src/replay.rs`, compiles functions saved
    from real runs (`WPCG_SAVE_DIR`) again and checks the machine code
    is byte for byte what it was, so the generator can be made cheaper
    without changing what it writes. Branch relaxation found each
    moved label, fixup and branch target by a binary search; it now
    walks them in the order they were bound, in step with the
    branches. A value's location state is one record (its register,
    slot, next use and place in the live list sat in seven arrays),
    the next-use scan reads one array of stamped entries, and a mask
    of the registers holding values lets a call visit only those it
    clobbers and a block's start clear only those.
  - Measured in the container (instructions, CPython 3.14 in
    parentheses): four `isinstance(i, int)` calls in a tier-2 loop
    2,120 to 1,321 (969), a subclass check 2,849 to 1,883, a tuple of
    classes 2,481 to 1,689. Over 808 functions (900,746 IR
    instructions) saved from `argparse`, `email`, and nine bench
    fixtures, the generator's cost fell from 2,169 million
    instructions to 2,075 million (2,408 to 2,303 an IR instruction).
    The battery's worst cases moved 0.4 percent: compiling is spread
    over a dozen phases of similar cost, and the generator's
    per-block work (block setup, edges, liveness) is half of it with
    only 3.9 values live into the average block.
  - Batch 117 (2026-12-19) is about threads and the memory a JIT
    compile passes through. A `threading.Thread` deletes `_target`,
    `_args` and `_kwargs` when its `run` ends, and an instance that
    deletes an attribute set before others keeps its values over a
    table of the names it has left (shared by instances that deleted
    the same way), where its class's positions no longer apply. Every
    read of such an instance in compiled code took the whole miss
    chain: `t._started` on a finished thread cost 2,600 instructions,
    72 before it ran. A site now remembers the name's position in that
    table, as it does for an instance with a published dictionary, and
    checks the name there before using it.
  - A thread handle's `join()` and `is_done()`, which `Thread.join()`
    and `Thread.is_alive()` call, are on the list of natives compiled
    code calls in place: both left compiled code at every call (`join`
    was kept off the list for `str.join`, which binds its receiver and
    never comes there; the handle's `join` waits as `waitpid` does).
  - The Linux allocator's rule for huge pages (batch 115) took a heap
    growing 2 MiB within 6 ms with no import in between as a program's
    large structure. A JIT compile's working memory comes and goes the
    same way, on the JIT's worker thread as often as not, and in two
    runs of `deltablue` in three its first compiles read as such
    growth: its peak was 29 MB or 36 MB by that alone. A compile now
    restarts the measurement as an import does; the peak is 29 MB on
    every run, with the frame JIT's compiles on the worker or not, and
    the programs that grow fast (`float_math`, `deque_ops`) still get
    huge pages at the same times.
  - Measured in the container (instructions, CPython 3.14 in
    parentheses): a read on a finished thread 2,608 to 212 (226), on
    any instance after such a deletion 2,303 to 206; `t.join()` of a
    finished thread 15,625 to 3,371 (2,716); `t.is_alive()` 13,747 to
    2,131 (1,124); a thread's whole start and join 136,600 to 124,900
    (63,800). The rest of that gap is spread over `Thread()` (31,400
    against 21,400), dropping a thread (12,000, its `Event`, `Condition`
    and handle), and calls in the new thread.
  - Batch 116 (2026-12-19) is about the memory a process starts with.
    On Linux a fault in the binary's code maps the 64 KiB around the
    page it touches, so where start-up's functions lie decides how much
    of the binary a process holds. The linker's symbol order
    (`crates/weavepy-cli/weavepy.order`) had gone stale again: a month
    of new code linked wherever the linker put it, and of the 28,454
    functions in a release build the order placed 8,062. Start-up ran
    2,123 functions, 3.4 MB of code, and held 8.5 MB of the binary's
    text. The order is now made from callgrind profiles of the release
    binary itself (start-up, four mixes of imports, the suite, the
    bench fixtures and the everyday cases, 117 runs), by a new script,
    `scripts/refresh-order-file.sh`, and it places 9,462 functions.
  - `scripts/extend-order-file.py` puts only the functions the start-up
    profile ran in the first group, where it kept the old order's
    entries that no profile ran there too (6,400 beside 2,100 that
    run). That was right while the profiles came from another build,
    whose names missed many start-up functions; from the binary the
    order is for, those entries only spread start-up over more 64 KiB
    blocks.
  - On Linux with glibc 2.36 or later the binary is linked with
    `-z pack-relative-relocs`: the 38,807 relocations that only add the
    load address to a pointer are a 12 KiB bitmap where they were 918
    KiB of records, which the loader read whole at each start and which
    stayed resident. The build looks for `GLIBC_ABI_DT_RELR` in the C
    library the link uses, and an older one gets the plain table.
  - Measured in the container, before and after (CPython 3.14): text
    resident at start-up 8.5 to 4.7 MB; the peak of `-c pass` 20.9 to
    15.2 MB (9.5); of `import json, argparse, pathlib` 23.8 to 17.9
    (10.8); the eight short library workloads' peaks down 4 to 5 MB
    each (`argparse` 35.0 to 29.7, `pathlib` 25.0 to 19.8, `logging`
    33.6 to 28.0); the bench fixtures' peaks 0.791 in geometric mean
    (`startup` 17.8 to 11.7 MB, `fib` 19.3 to 14.6), their times
    unchanged.
  - `import decimal` brought in `re` and `locale`, which CPython's C
    module doesn't: the pure-Python module compiled its number parser
    and its format-specification pattern at import, and built its
    infinity and NaN constants by parsing strings. The parser and the
    pattern are made on first use, the constants and the special
    strings (`'Inf'`, `'-nan'`) are built without them, the rounding
    tests that used a regular expression are string tests, and `locale`
    is imported by the three functions that read it. `zoneinfo` took
    `calendar` for `isleap` and `monthrange`, which it now has its own
    copies of. Instructions to import, in the container: `decimal`
    40.6 to 16.3 million (CPython 11.1), `statistics` 47.3 to 41.6
    (40.2), `zoneinfo` 61.4 to 52.1 (17.4).
  - Batch 115 (2026-12-19) is about memory the process gave back and
    took again, and about a cache that had stopped caching. The frame
    JIT's worker thread used to collect its heap each time its queue
    emptied, which is after nearly every compile while a program warms
    up, and the collection it asked for is mimalloc's forced one: it
    purges every free range of every arena, the interpreter thread's
    among them. The next compile, a few milliseconds later, faulted its
    scratch memory back in page by page, and so did whatever the
    program had just freed (31 MiB purged over a 13 ms `pathlib` run
    that compiled fifteen functions). The worker now tells the
    allocator whether it has only run out of work (its pages go back to
    their arenas and stay resident for the purge delay, as any freed
    page does) or has had none for 20 ms, when the burst is over and
    the memory goes back to the system. A fork still finds the worker
    standing still: it wakes from its wait at the 20 ms mark, marks
    itself active and holds for the fork as it does between compiles.
  - On Linux those purges had a side effect that a small program's
    peak relied on: each one broke up the transparent huge pages its
    sparse heap had been given. mimalloc gives every size class of
    blocks from 84 to 512 KiB a 4 MiB page of its own at an aligned,
    wholly free range, so the ten such blocks a short library program
    allocates (the files it imports, a cache's table) each landed past
    the 16 MiB kept without huge pages: 12 MB resident for 1.4 MB of
    data, most of it freed again. Without the purges the peak rose 5 to
    10 MB. The first arena on Linux is now 128 MiB with no huge pages
    anywhere, and at each of the runtime's memory ticks the process
    looks at its anonymous resident memory: once that reaches 16 MiB,
    or grows by 2 MiB at 2 MiB every 6 ms or faster with no import in
    between, the arena past its first 16 MiB is advised for huge pages
    (a program building a large structure takes a page fault for every
    4 KiB of it without them). Code warming up grows the heap by about
    a megabyte every ten milliseconds, where the bench gate's
    `float_math` and `deque_ops` grow five times as fast. Static
    splits were tried first and don't work: any range with huge pages
    past the first 32 MiB catches the 4 MiB pages.
  - Measured in the container, the build before against this one. The
    eight short library workloads (`argparse`, `pathlib`, `logging`,
    `urllib`, `fnmatch`, `configparser`, `difflib`, `inspect`): process
    CPU 272.5 to 218.5 ms in all, wall time 196.4 to 176.2 ms, and peak
    resident memory down by a fifth to a third (`pathlib` 38.6 to 30.4
    MB, `argparse` 49.3 to 38.7, `difflib` 45.1 to 30.1, `logging` 48.0
    to 37.2), with `pathlib`'s minor faults 900 to 574. The bench
    gate's fixtures: kernel times 0.991 in geometric mean and peaks
    0.902 (`nbody` 39.6 to 25.8 MB, `str_methods` 32.8 to 23.4,
    `datetime_ops` 31.3 to 24.1), the worst being `float_math` at 1.04
    in time and 1.07 in peak and `deque_ops` at 1.03 in time. The
    suite's 33 programs as whole processes: wall time 0.993 and peak
    0.805 in geometric mean. On the Mac, where the purge was the whole
    of it, the eight workloads' main-thread time reads 171.5, 325.7 and
    768.8 ms at one, three and ten times their length before, and
    172.8, 318.8 and 752.3 after.
  - The cache that had stopped is the one for compiled regular
    expressions (`_sre._cache_get`: a later process takes a pattern's
    program from disk instead of running the Python compiler again). It
    kept every result in one directory, stopped storing at 4,096 of
    them with no way of dropping one, and counted the directory's
    entries in every process that had a result to store. A machine
    that had once seen that many patterns (a test suite's, a fuzzer's:
    both machines these measurements are made on) never kept another,
    so every later process compiled each newer pattern again after
    reading four thousand names: 2.6 ms for the first `re.compile` of
    a process and 0.5 to 0.8 ms for each one after, where CPython takes
    0.12 and 0.06 to 0.09. Results now live in 256 shards by the top
    byte of the key's hash, 16 to a shard; storing into a full shard
    drops its oldest result by modification time, which a read renews
    at most once a day, so the ones dropped are the ones nothing asks
    for; and the earlier layout's files are removed 32 at a time by
    processes that store something. From the second process on, the
    same patterns cost 0.19 to 0.25 ms for the first and 0.07 to 0.10
    for the rest.
  - Registering a compiled pattern built each character set's table
    of its first 256 code points by asking about each one, a walk of
    the set every time: some 26,000 instructions a set, a tenth of what
    compiling a short pattern cost and a third of what taking one from
    the cache did. A set made of literals, ranges, bitmaps and
    categories (nearly all of them) now fills its table in one walk,
    with each category's table worked out once a process. `marshal`'s
    writer kept the identities of what it had written in a map hashed
    with SipHash and grown a doubling at a time; it uses the address
    hasher the runtime's other identity maps use and makes room for a
    container's items before writing them. And the regex compiler
    stops serializing programs once the cache has taken the 256 a
    process may store. In instructions in the container: a pattern
    taken from the cache 205,730 to 125,858; one compiled after a
    thousand others 581,792 to 422,910 (CPython 290,000);
    `marshal.dumps` of a list of 200 ints 163,167 to 62,830 (32,993),
    of 100 strings 107,386 to 55,164 (16,893), of a cached regex
    program 20,857 to 12,478 (8,465).
  - The frame JIT also takes, without waiting on the second tier, a
    code object that tier has spent no analysis on and whose loops ran
    only a few iterations a call over its first 32 calls: what made
    such code hot is its calls, and a loop that short isn't one the
    second tier enters (`inspect`'s `_signature_from_callable`, some
    two iterations a call, ran interpreted for thousands of calls, as
    did `argparse`'s `_parse_known_args`). `WEAVEPY_FRAME_JIT_BOUND=0`
    turns that off. It is worth 1 to 2 percent over the eight workloads
    at three and ten times their length, and 6 percent on `inspect` at
    ten.
  - Left over: `graph_search` in the suite grows its heap inside
    native loops, where the runtime ticks rarely, so it gets its huge
    pages late and runs 5 to 8 percent slower with a peak 4 to 15
    percent higher. A pattern that isn't in the cache still costs 1.2
    million instructions to compile over a process's first hundred
    against CPython's 0.29 million (the same Python code, run cold and
    then compiled), and 0.42 million once the parser is warm, with no
    one function to blame: the parser's global reads, type tests and
    calls each cost a little more than CPython's. And on the Mac a
    `pathlib` run still takes about 960 page faults more than
    CPython's, all first touches of memory the JITs use.
  - Batch 114 (2026-12-19) is about generators that live for a few items:
    made, resumed once or twice, and dropped, alone or as the stages of
    a pipeline. A generator function called from compiled code with
    exactly its positional parameters makes its generator in one helper,
    the arguments moved into a pooled frame with no binder in between,
    and a body whose first resume has been seen to run in its native
    code is born armed for it, so `for v in gen(x)`, `next(gen(x))`,
    `a, b = pair(x, y)` and the builtins that drain a generator enter
    that code on the first resume, where the first resume of every
    generator took the full path and only the second was direct. A call
    of a generator function inside another generator's native step (a
    stage that starts the stage before it, `for x in scaled(xs, 2):
    yield x + 1`) makes the generator in place; the step used to stop at
    the call and finish in the interpreter each time the pipeline
    started. `x in gen` with an int, bool, str or `None` on the left
    steps the generator in place and compares each item without a call,
    and an item it can't compare that way goes to the general
    comparison with the generator where it stood. A generator resting
    in `yield from` over a list, tuple or range hands out the iterator's
    next item without entering its body, and at the iterator's end goes
    on in the body's native code. Instructions in the container, with
    CPython 3.14's beside them: `for v in one(i)` 2,443 to 1,776,
    CPython 1,153; a loop over a two-item generator 2,872 to 2,070,
    CPython 1,344; over an empty one 1,976 to 1,471, CPython 951;
    `next(gen(xs))` 2,696 to 2,161, CPython 1,510; `next(empty(),
    None)` 2,208 to 1,764, CPython 1,170; `a, b = pair(i, i)` 2,915 to
    2,233, CPython 1,544; a first `send` to a new accumulator 4,124 to
    3,045, CPython 2,287; `next(g); g.close()` 3,148 to 2,613, CPython
    1,628; `3 in gen(xs)` 4,453 to 2,873, CPython 2,271; `yield from a;
    yield from b` drained by a loop 5,606 to 4,464, CPython 2,625;
    `yield from xs` over three lists 7,532 to 6,191, CPython 3,571; a
    two-stage pipeline over three items 9,597 to 5,517, CPython 3,762;
    a method generator, `for v in r.items()`, 5,671 to 3,051, CPython
    1,606; a filter stage 3,060 to 2,406, CPython 2,312; a scaling
    stage 3,720 to 2,935, CPython 2,176; a loop over `zip(scaled(xs,
    2), xs)` 6,589 to 5,963, CPython 4,263; over `enumerate(scaled(xs,
    2))` 5,601 to 4,937, CPython 3,612; `list(gen(xs))` of five 4,093
    to 3,781, CPython 3,326; and `sum(gen(xs))` 4,030 to 3,722, CPython
    3,027.
  - One fix came out of the tests: the second tier kept a generator
    that a call returned in its pin table, so a suspended generator
    dropped in a loop the tier had just compiled ran its `finally`
    block late. Generators take no pin now, as instances with `__del__`
    take none.
  - Measured and left out: a lane that evaluated a small Python
    function called in a generator's step. It helped
    `tuple(r.items())` 9 percent and cost loops over such generators 20
    to 30 percent, because it kept them off the lazy resume that runs
    the callee in line.
  - Left over, in instructions against CPython's: a generator's life
    (made, started and retired) still costs about 500 instructions more
    than CPython's, which keeps one- and two-item loops at 1.5; a
    recursive tree walk runs at 2.0 with `yield from` (23,622 to
    21,321, CPython 10,549) and 2.3 with a nested loop; delegation to
    another generator at 1.6; and a generator whose body calls a Python
    function, drained by a builtin, at 1.9.
  - Batch 113 (2026-12-19) comes from a sweep of what classes written in
    Python cost where the language calls them for the program: an
    operator's method, a call of an instance, an instance handed to a
    builtin that iterates it, and an instance used as a key. An operator
    whose method is a small Python function (`a < b` through `__lt__`,
    `a == b`, `d[k] = v` through `__setitem__`, `x in d` through
    `__contains__`) runs the method's body in line in compiled code, as
    a plain call of a small method has for some time, where each
    operator left for a helper that bound the method and evaluated it.
    So does `obj(x)` of an instance whose class defines `__call__`, and
    a reflected operator (`2 * v` through `__rmul__`) and a unary one
    (`-v`) call their methods directly. The test a dataclass's
    comparison starts with, `if other.__class__ is self.__class__:`, is
    one comparison of the two class words. Instructions in the
    container: `a < b` 852 to 329, CPython 891; `a == b` 901 to 332,
    CPython 943; `d[k] = v` 1,524 to 237, CPython 890; `x in d` 866 to
    276, CPython 969; `obj(x)` 1,044 to 318, CPython 1,212; `2 * v`
    2,868 to 1,802, CPython 2,083; `-v` 2,333 to 1,776, CPython 1,892;
    `a < b` where the method calls another 1,017 to 540, CPython 1,393;
    a dataclass's `p == q` 1,262 to 710, CPython 1,348; and a miss that
    a `__getattr__` hook answers 1,178 to 846, CPython 951.
  - A class that wraps a list or a tuple and says so (`def
    __iter__(self): return iter(self.items)`, the commonest `__iter__`
    there is) is seen through. Where a builtin is about to iterate such
    an instance and do nothing else with it (`list(d)`, `tuple(d)`,
    `set(d)`, `sorted(d)`, `sum(d)`, `min`, `max`, `any`, `all`,
    `sep.join(d)`, `xs.extend(d)`, `[*d]`, `enumerate(d)`, `zip(d, e)`,
    `map`, `filter`, a `for` loop, an unpacking, `x in d` of a class
    with no `__contains__`), the sequence takes the instance's place on
    the operand stack and the builtin's lane for an exact list or tuple
    runs, where each made a call of `__iter__`, a second of `iter`, and
    drained a cursor an item at a time. The shape is read from the
    method's bytecode, once for a class version; the attribute must
    hold an exact list or tuple; `iter` must be the builtin; the class
    must have no `__length_hint__`, and a `__len__` only of the same
    shape; and nothing may be tracing. An instance that nothing else
    holds keeps the general path, which is where a `__del__` would be
    seen to run. Instructions: `list(d)` 3,518 to 2,040, CPython 1,967;
    `tuple(d)` 3,501 to 1,814, CPython 1,641; `set(d)` 4,733 to 2,857,
    CPython 2,462; `sorted(d)` 3,370 to 2,411, CPython 2,480; `sum(d)`
    4,246 to 1,924, CPython 1,664; `max(d)` 3,648 to 2,726, CPython
    1,882; `any(d)` 2,658 to 1,833, CPython 1,251; `", ".join(d)` 4,361
    to 2,320, CPython 2,413; `xs.extend(d)` 6,024 to 1,982, CPython
    1,807; `[*d]` 3,916 to 1,563, CPython 1,720; a loop over
    `enumerate(d)` 9,338 to 4,603, CPython 3,400; over `zip(d, e)`
    8,429 to 6,211, CPython 5,051; `a, b = d` 3,928 to 1,135, CPython
    1,185; and `4 in d` 4,845 to 1,597, CPython 1,666.
  - A loop over `enumerate` or a two-source `zip` of generators ends in
    its lane when a source finishes, where the end of every such loop
    went back through the general step: `enumerate(gen(xs))` over five
    items 9,160 to 5,863 a loop, CPython 4,163; `zip(gen(xs), ys)`
    10,359 to 7,000, CPython 4,840; and over instances whose `__iter__`
    is a generator method, 10,690 to 7,632 (CPython 4,430) and 11,860
    to 8,712 (CPython 5,107).
  - An object hashed by identity (an instance of a class that defines
    neither `__hash__` nor `__eq__`, or a class) is a key the in-place
    lanes take: its hash is its address, mixed as `object.__hash__`
    mixes it, and no other key can equal it. `s.add(o)`, `set(objs)`,
    `frozenset(objs)`, `d[o] = v`, `d[o]`, `d.pop(o)`, a tuple of such
    objects as a key, and the scans (`o in xs`, `xs.index(o)`,
    `xs.count(o)`, `xs.remove(o)`, which compare by identity and need
    call nothing for a list of plain values or of the same class) all
    ran the general path, which looks `__hash__` and `__eq__` up for
    each. Instructions: `s.add(o)` 1,135 to 351, CPython 421;
    `set(objs)` of eight 7,344 to 2,466, CPython 2,317; `frozenset`
    6,480 to 2,907, CPython 2,321; a seen-set loop 12,910 to 5,569,
    CPython 5,200; `d[o] = i` 617 to 453, CPython 406; `d[o]` 507 to
    428, CPython 459; `d.pop(o)` 1,330 to 1,092, CPython 940;
    `d[(o, q)] = 1` 1,693 to 1,053, CPython 869; `o in xs` of a list
    1,608 to 600, CPython 1,034; of a tuple 1,548 to 545, CPython 918;
    `xs.index(o)` 2,152 to 1,112, CPython 1,429; `xs.count(o)` 2,117
    to 1,068, CPython 1,369; and `xs.remove(o)` 2,074 to 953, CPython
    1,571.
  - What the wrapper test costs everything else: a builtin called with
    one instance that isn't a wrapper reads one word of its class
    first. `enumerate(obj)` of an instance with a generator `__iter__`
    went from 3,776 instructions to 3,901 (CPython 1,794), `zip` from
    4,085 to 4,179, `iter(obj)` from 2,611 to 2,686 and `list(gen(xs))`
    from 4,121 to 4,161; a call with no instance for its one argument
    tests one tag (`list(xs)` 887 to 871).
  - One test fix: a bundled asyncio test armed a 10 ms alarm and slept
    for 50 ms, and macOS CI delivered the alarm later than that once.
    It now polls until the handler has run.
  - Left over, in instructions against CPython's: `abs(v)` through a
    Python `__abs__` at 1.57; `x, y = p` through a generator `__iter__`
    at 1.45; `max(d)` and `any(d)` of a wrapper at 1.45 and 1.47 (the
    shape's check is most of what is left); `xs == ys` of two lists of plain
    instances at 1.45; and everything a short-lived generator does: a
    call that makes one and drops it costs 1,759 instructions against
    910, a loop over a one-item generator 2,445 against 1,153, and a
    builtin draining an instance through a generator `__iter__` runs at
    1.25 to 1.8.
  - Batch 112 (2026-12-18) comes from a new sweep of whole programs
    (thirty-four classic ones, a few hundred lines in all, each checked
    against CPython's output), which found what the per-operation
    sweeps can't: code that is fast in pieces and slow together. The
    worst, a block cipher's rounds written as one function with nested
    helpers, ran at 1.5 times CPython's instructions while each of its
    pieces ran ahead. The second tier had compiled only the two
    four-by-four loops at the top of the round, entered them at their
    back edge on every round and handed the frame back twenty-one
    iterations later, and its hold on the code kept the frame JIT from
    ever compiling the rest of the round (the slices, a comprehension,
    the calls and the stores), which ran interpreted for good. Each
    native run now counts its loop iterations, and when a code object
    gets hot in the interpreter four times in a row with less than
    three times as much work done natively as interpreted, the frame
    JIT takes it. Instructions in the container: a round 84,472 to
    43,603, CPython 57,630; the whole program 253.5M to 130.7M,
    CPython 172.9M. No benchmark fixture meets the rule.
  - A new string is born knowing its length in characters when it is
    short ASCII text (up to 256 bytes, tested with a few vector loads
    as it is made), where every string but a literal, a slice or a split
    field counted its characters at first need. The count itself is
    cheap; what cost was that the first `len(s)`, `s[i]` or slice of a
    string without one left each in-line lane for the general one. The
    first `s[0]` of a string made by `%`, an f-string, `str(n)`,
    `join`, `+`, `repr`, `*`, `format`, `splitlines`, `partition`,
    `rsplit`, `json.loads` or `re.sub`: 400 instructions to 140,
    CPython 182. The first `len(s)`: 288 to 223, CPython 242.
  - A generator whose first resumes ran in the interpreter, before its
    body compiled, kept the frame shell they made, which holds its
    locals, and a frame whose locals are held elsewhere is never armed
    for its native resumes: a stage of a pipeline, one object resumed
    for every item, paid every resume's checks for good. The shell is
    dropped where nothing else holds it. A generator that another
    generator's step resumes (`for line in it:` inside a stage) goes
    straight to its native code when armed, and a clean step there
    arms it; a stage that does work on each item of the generator it
    loops over is armed too, where any generator on top of the stack
    kept its resumes on the long path for a relay it never makes; and
    a clean step on the nested path takes back the mark an interrupted
    step leaves on the body, which only the outermost path cleared (so
    that one periodic stop turned the fast resumes off for the rest of
    a long run). Instructions an item: `yield len(s)` in a loop over a
    list 679 to 460, CPython 367; `yield int(s[0])` 1,112 to 893,
    CPython 766; a parse stage over a source stage 5,734 to 5,238,
    CPython 5,473; with a filter stage after it, over 140,000 items,
    6,259 to 5,583, CPython 5,874; the same under `itertools.groupby`
    and a `sum` of each group 8,180 to 7,254, CPython 6,663.
  - A regular expression search asks an automaton where to try. The
    backtracking matcher was entered at every position the pattern's first
    requirement allowed, so `agggtaaa|tttaccct` over text full of `a`s and
    `t`s entered it at half the positions and failed a few characters in:
    278 instructions a character, twice CPython's. A pattern's searches over
    a byte subject (bytes, or an ASCII string) now keep an account of what
    they spend, and once that is 1.5 million instructions at one and a half
    times what an automaton would have cost, the pattern's compiled code is
    translated to an expression over bytes that accepts every string the
    pattern can match (each single-character test becomes the class of the
    bytes the matcher's own test accepts, a lookaround counts as met and a
    backreference as any text) and built into a lazy automaton with the
    `regex-automata` crate. A search then asks the automaton for the next
    candidate start and runs the matcher there as before, so the match, its
    end and its groups are exactly the backtracking matcher's; the automaton
    only rules positions out. A pattern whose matches turn out dense, or
    whose automaton lets through four times what the matcher takes, goes
    back to the plain scan, and a pattern whose account shows nothing to
    gain rests uncounted for 65,536 searches. `WEAVEPY_SRE_PREFILTER=0`
    turns the automaton off, `always` builds it at the first search and
    `trace` reports each decision. The plain scan itself finds the next
    candidate of a byte subject with `memchr` over one to three first bytes
    or a 256-bit table, past the first eight positions, which are tested one
    by one. Instructions in the container, per character of a long text:
    `findall` of two alternatives 278 to 1, CPython 138; of two alternatives
    with classes 607 to 1, CPython 257; `sub` of four alternatives 376 to 2,
    CPython 148; `sub` of `c[at]g` 45 to 12, CPython 39; `split` on `X+` 40
    to 15, CPython 142. Per call: a search for an address in a page of text
    25,609 to 4,664, CPython 35,771; for a date 7,435 to 5,470, CPython
    19,651; a miss of two words 186,748 to 53,118, CPython 349,212;
    `findall` of numbers 336,273 to 151,635, CPython 310,109; `finditer` of
    capitalized words 75,924 to 52,893, CPython 214,848; `sub` with a
    function 77,386 to 54,287, CPython 229,565; a case-insensitive search of
    a log line 9,938 to 6,003, CPython 24,597. The patterns that match at
    nearly every position pay for the bookkeeping: `findall` of `\w+`
    183,578 to 190,866 (CPython 292,995), `sub` of a vowel 127,888 to
    133,898 (CPython 217,728). An automaton costs about 0.9 million
    instructions to build, and the engines add 740 KB to the binary.
  - A pattern that starts with two or more literal characters (`ERROR
    \d+`, `host3 \w+`, a plain word) finds each candidate with one
    vectorized search for the whole prefix (`memchr::memmem`), where
    the scan found the first character and compared the rest at each
    one. Instructions in the container, per call over a page of log
    text: `findall` of `ERROR \d+` 187,747 to 56,188, CPython 248,518;
    a search for a phrase that isn't there 148,375 to 14,600, CPython
    192,205; `sub` of a word 247,965 to 118,379, CPython 395,827;
    `split` on `host3 \w+` 156,146 to 93,333, CPython 305,572.
  - A second sweep of whole programs (forty more) found loops over
    lists of `__slots__` objects at 1.5 times CPython. A member read
    off a subscript (`xs[j].key`) has no local to key a path on, and
    two things followed. The interpreter's lane for such a read
    remembered the member's place in its own stamp and never in the
    site's field slot, which is what the frame JIT reads to lower the
    read in line, so compiled code called the helper for every read
    (186 instructions). And the second tier kept loops whose only
    object work was such reads and stores, at some 340 instructions
    each through its general attribute call; a loop needs twelve typed
    operations for each of them now, or it goes to the frame JIT.
    Instructions an iteration: a scan for the smallest key 1,234 to
    323, CPython 495; a compare of neighbours 1,292 to 355, CPython
    676; a selection sort's inner loop 603 to 323, CPython 411; a sum
    of one member 679 to 309, CPython 788; a store into a member 563
    to 294, CPython 511; a store through a descriptor's `__set__`
    4,495 to 2,985, CPython 1,831.
  - A dictionary keyed by instances whose class defines `__hash__` and
    `__eq__` in Python (a point, a state in a search) answers `d.get(k)`
    and `d[k] = v` in place when both are leaves: the hash evaluated
    without a frame, the probe comparing by identity and then by the
    leaf `__eq__`, where both left compiled code for the general call
    (`d[k]` already stayed). Instructions: `d.get(k)` 5,981 to 3,336,
    CPython 3,549; `d[k] = v` 6,723 to 3,291, CPython 3,249;
    `d[k] = d.get(k, 0) + 1` 15,135 to 6,274, CPython 6,291; with a
    `__hash__` alone, the get 3,994 to 1,938 (CPython 2,090) and the
    store 4,716 to 1,893 (CPython 1,790).
  - `isinstance(x, C)` in compiled code checks in line that the callee
    is the builtin and calls one small helper that answers and gives
    the operands up, where the site's general leaf helper sorted out
    the builtin, the argument count and the releases on every call;
    and a truth test of a `bool` on the stack (a builtin's answer) is
    read in line. Instructions a call, with the test: 557 to 432,
    CPython 867; against a tuple of classes 1,066 to 928, CPython
    1,381.
  - A store through a property's Python setter (`p.x = v`) runs the
    setter's body in line in compiled code, under the guards a
    getter's body has (the receiver's class at the version the site
    saw, the property still holding that setter, its code not
    swapped), its result dropped; a body that has to leave builds its
    activation as an inlined call's does, marked as a store. Such a
    store ran the setter without a frame through the general leaf
    evaluator at some 500 instructions, or, for a setter that calls,
    through the full direct call at 1,000. The interpreter's store
    records the setter at its site as compiled code's did, so the
    first compile sees it, and a site remembers a setter that needs
    its call too. Instructions a store: `self._x = v` as the body 767
    to 240, CPython 858; with a range check 872 to 255, CPython 962;
    on a list's elements 842 to 315, CPython 1,051; `p.x += 2`, 909
    to 398, CPython 1,301; a setter that calls `max` 1,283 to 502,
    CPython 1,244; one that calls a method 2,141 to 482, CPython
    1,412; one that checks `isinstance` 1,282 to 604, CPython 1,082.
  - It also fixes `isinstance(x, None)` and `issubclass(C, None)`,
    which answered as if `None` were `NoneType` (so `isinstance(None,
    None)` was true) where CPython raises `TypeError`; `None` stands
    for `NoneType` only as a member of a union (`int | None`).
  - And it fixes a frame walk under a class whose dictionary has a key
    that isn't a string. Compiled code's path for an attribute its
    caches miss looked names up in such a class before handing the read
    to the interpreter, so the key's Python `__eq__` ran without the
    reading frame published, and `sys._getframe(1)` there named that
    frame's caller. A bundled test of this had failed with the second
    tier off; with the loops above going to the frame JIT it failed by
    default. The path now leaves such a class's reads to the
    interpreter at once.
  - It also fixes a frame walk, which `test_typing` had been failing two or
    three runs in twelve since well before this branch (it had passed for a
    load flake). When an inlined callee leaves compiled code, its frames are
    built and put on the list of callers that wait for their callees; that
    push did not first register the older activations still running without
    frames. Under `isinstance(x, P)` of a runtime-checkable protocol, the
    caller's `__instancecheck__` runs lazily, `abc`'s native check calls
    `__subclasscheck__` under it, and `__subclasscheck__` asks who its
    caller is through two small helpers that are inlined into it: the
    helpers' frames were listed first and the `__instancecheck__` frames
    above them at the next settle, so `sys._getframemodulename(3)` named
    `typing` where `abc` was calling, and typing raised "Protocols with
    non-method members don't support issubclass()" for an `isinstance` call.
    The push settles the older activations first.
  - Batch 111 (2026-12-18) follows `unittest.mock` down, whose `Mock`
    is a class with a `__getattr__`, a `__setattr__`, properties that
    take defaults, a real `__dict__` and a tuple subclass built with
    keywords, each of which left compiled code. A property read on a
    class with a `__getattr__` hook runs its getter in place and hands
    the hook an `AttributeError` the getter raises, where every such
    read took the full handler; a getter with defaults beside its
    receiver (`def _get(self, name=name)`) is evaluated as a leaf with
    them filled in. It also fixes a read: with the second tier on, a
    warm read of such a property whose getter raised `AttributeError`
    raised it past the hook, because the site's remembered getter ran
    as a call of its own; a hooked class's getters are no longer
    remembered there. Instructions in the container: a leaf property
    on a hooked class 7,030 to 423, CPython 864; a getter that calls
    7,178 to 661, CPython 983; a getter with a default 7,113 to 1,067,
    CPython 1,135.
  - `object.__setattr__(self, name, value)`, which a class's own
    `__setattr__` ends in, is called in place as an unbound builtin
    method (only bound ones were), stores into a real `__dict__`
    without its body, and calls a property's Python setter directly
    with the call's result made `None`, where the builtin's body ran
    the setter as a nested call. A store into an instance whose class
    has its own `__setattr__` skips the plain store's lanes, which each
    proved again that they don't apply; a store into one whose class
    has its own `__getattribute__` (which has no part in a store) takes
    them, where each left compiled code. Instructions: a hooked store
    into a real `__dict__` 9,241 to 2,155, CPython 1,755; a hooked
    store through a property's setter 12,250 to 5,256, CPython 3,678.
  - A keyword call of a class with a Python `__new__`
    (`Call((args, kwargs), two=True)`) binds `__new__` and then
    `__init__` in place, in the interpreter's loop and in compiled
    code, where both went through the generic binder. The memo of a
    constructor's keyword binding, keyed by addresses, takes a count
    of dropped code objects into its key, so that no entry is read for
    code allocated where dropped code was. Instructions:
    `NW(v, two=True)` 10,707 to 4,806, CPython 4,182; of a tuple
    subclass 8,647 to 4,114, CPython 3,313; `m(i)` of a `Mock` 9,764
    to 4,355, CPython 2,770; `m.method(i)` 14,065 to 6,631, CPython
    4,272; `m.assert_called_with(1)` 4,501 to 2,400, CPython 1,406.
  - The store into a real `__dict__` unmasked an older fault. A value
    that died inside a builtin's call run in place (the one
    `object.__setattr__(h, "held", None)` displaces, the temporary of
    `id(D())` or `isinstance(D(), C)`) had its `__del__` run at the
    next call or back edge instead of before the next instruction, for
    the few hundred runs a site takes to settle; the test of it passed
    only because another call in its loop kept the fast path off. The
    interpreter's loop now runs what the call queued as soon as the
    call ends.
  - Batch 110 (2026-12-18) starts with a fix. A bundled test failed in
    about one gate run in fifty, which looked like load and was the hash
    seed: with `PYTHONHASHSEED=96` it failed every time. A class
    summarizes its instances' attribute names by six bits of their
    hashes, and when a name may be among them, a reading site remembers
    the search (the table of names and how many of them precede the
    name) so that the next instance over the same table answers without
    one. The memo named the table by its address, with no class version
    beside it, so the table of a class made and dropped in a loop left
    its memo to whichever later table took its address. When two
    attribute names shared a summary bit (one seed in sixty-four for a
    given pair), a read through an instance that held the name itself
    gave the class's value, and a call of a callable the instance held
    called the class's method. Each table now carries an id no other
    table gets (a private table takes a new one when a name is removed
    from it in place), and the memo holds that. Two newer memos that
    took an instance's table by address beside a class version now take
    only the class's own table, which lives as long as the version: an
    instance's table after a deletion can die first.
    `WEAVEPY_FRAME_JIT_LAG=ms` holds each background compile back, a
    debugging aid for failures that do depend on the worker's timing.
  - A sweep of 134 library idioms against CPython (geometric mean 0.97
    of its instructions) put `unittest` and `unittest.mock` at the top.
    `assertEqual(a, b)` calls `assertion_func(first, second, msg=msg)`,
    a keyword call of a bound method kept in a name, which left compiled
    code at every call: only a method the call alone holds was expanded
    into its function and receiver. A method something else holds is
    expanded too, as CPython's `CALL_KW` does. The helper that picks the
    function is evaluated without a frame, where `type(x)` went through
    the constructor arms (now the argument's class, directly) and
    `return self._baseAssertEqual` resolved the method again at every
    read (now bound from the site's memo of the class's function).
    Instructions in the container: `assertEqual(i, i)` 9,869 to 4,233,
    CPython 2,625; of two lists 3,161 to 2,005, CPython 1,320.
  - A call of a callable an instance holds (`self.fn(x)`, a strategy or
    callback object) checked the site's memo of where the instance keeps
    it only after the method lanes had missed; it's now the second check
    (`o.fn(i, 1)` 384 to 273, CPython 654; through a method 483 to 372,
    CPython 938; a `__slots__` member 390 to 280, CPython 651; a builtin
    held 501 to 390, CPython 586). A site that calls one method name
    over more classes than it has entries for found the class's function
    in the shared table and then searched the instance's names for a
    shadowing value at every call; the table's entry now keeps the proof
    (the class's names and how many precede the method's), so the next
    instance compares two words (`x.eval()` over eight classes 559 to
    458, CPython 652; a recursive walk of a tree of three node classes
    548 to 506 a node, CPython 675). A `functools.partial`'s direct call
    reads the partial's fields once.
  - Batch 109 (2026-12-18) came from a per-function profile of a thread
    pool's worker and submitter, and from sweeps of call shapes against
    CPython. Every `threading.Condition` over an `RLock` (the default)
    kept its attributes in a real dictionary: `__init__` stored three
    attributes only when the lock has them, ahead of `_waiters`, and an
    instance whose stores don't follow the class's shared order gives up
    the shared layout. `_waiters` is now stored first (`Condition()`
    15,260 to 10,483 instructions in the container, CPython 8,462;
    `Future()` 15,775 to 13,054, CPython 10,182; `pool.submit(f).result()`
    99,478 to 76,957, CPython 48,208).
  - A call that spreads keywords into a builtin (`sorted(*a, **kw)`, a
    wrapper's `fn(*args, **kwargs)` around `print`, `int`, `dict`,
    `d.update`, or `str.split`) left compiled code for the dispatch, some
    9,500 instructions against CPython's 3,000. It now runs in place:
    the keywords are bound from the dictionary to a pooled list, and the
    builtin is called without a registered activation unless it asks for
    one (`sorted` 10,082 to 3,080, CPython 3,433; `int` 9,309 to 3,406,
    CPython 3,353; `print` 10,401 to 3,550, CPython 4,066; `d.update`
    9,279 to 3,063, CPython 2,501; `print(*a, file=f)` 8,639 to 4,399,
    CPython 5,478). A forwarding call whose `**kwargs` is empty binds a
    Python callee that takes `**kw` in place too (4,127 to 2,452,
    CPython 1,691), a star call of a builtin tries the native lane
    before the Python ones (`f(*a)` of a builtin 1,941 to 1,783), and
    `ValueError(*args)` builds the instance in place (3,347 to 1,399,
    CPython 783).
  - An exception class with a Python `__init__` called with keywords
    (`raise ApiError("not found", code=404)`) took the general
    constructor: the direct paths declined every class under
    `BaseException`, whose `__new__` seeds `args`. They now seed `args`
    from the positional arguments and enter `__init__` as for any class
    (`E("x", code=2)` 9,297 to 4,051, CPython 3,895; raised and caught
    9,826 to 4,491, CPython 4,749).
  - A `functools.partial` over anything but a pure leaf function or a
    builtin ran its target under the native `__call__`, in a nested
    loop. With positional arguments stored, its call now runs as a call
    of the target over the stored arguments and the call's: a compiled
    function is entered directly, a method bound to a leaf is evaluated
    in place, and a class is constructed as a plain call constructs it.
    The same holds for `cb(*args)` (instructions per call:
    `partial(obj.method, 1)(2)` 5,286 to 853, CPython 983; over a
    function with a loop 2,827 to 2,007, CPython 1,579; over a class
    4,978 to 2,096, CPython 1,921; `p(*args)` over a leaf 5,081 to
    1,466, CPython 890; a list of four partial callbacks called with
    `cb(*args)` 5,476 to 2,065, CPython 1,210).
  - A fix the new tests found: a temporary with a `__del__` that died at
    a test (`if make() is None`, `if x in make()`, `if not make()`) was
    finalized late, at the next instruction that polls, in both the
    interpreter and compiled code. The tests' releases now run a queued
    finalizer before the instruction the branch goes on at.
  - Batch 108 (2026-12-17) came from a sweep of sockets, HTTP, and thread
    pools against CPython. A buffered stream over a raw stream written in
    Python (every `socket.makefile`, so `http.client`, `urllib`,
    `http.server`, and `socketserver`) copied its whole read-ahead out and
    back on each call and zero-filled two 128 KB buffers per fill, which
    made a line written to a socket file and read back twenty times
    CPython's cost. The read-ahead is now one `bytearray` that carries the
    offset of its first unread byte, pending writes are appended in
    place, a fill reads into a scratch buffer the stream keeps, and each
    call finds the raw stream and checks that it is open in one pass.
    `closed` of a stream whose class keeps `IOBase`'s property is read
    from its flag.
  - Three exits from compiled code that the socket code showed are general.
    A property whose getter is a builtin (`raw.closed`, a stream's `name`)
    is remembered for the site with the class's version and called in
    place, where each read walked the whole miss chain. A method call on
    an instance whose attributes sit in a real dictionary (one a native
    type filled, or one given by `obj.__dict__ = d`) takes the site's
    cached method after one probe of that dictionary, where it refilled
    the cache on every call. A `for` loop over an instance whose
    `__next__` is native (`for line in sock_file`) steps it in place.
  - Thread pools: a function that enters a `with` block before its first
    loop is compiled after two heat triggers, where it waited for the
    second tier through some 8,000 calls (`Future.set_result` ran
    interpreted for a pool's first 8,000 jobs). `SimpleQueue.get` on an
    empty queue raises `Empty` or waits on the queue's gate natively,
    and `get_nowait` and `put_nowait` have halves that compiled code
    calls in place.
  - Smaller ones: `Logger.findCaller`'s walk up the frames is native;
    `memoryview(data)[a:b]` of a view no name holds builds the slice
    without the whole view; the second tier remembers the pin of a list's
    element by its index, so a loop over the same list finds each without
    hashing its address (the `richards` fixture runs 6 percent fewer
    instructions); `asyncio.get_event_loop` stays in compiled code.
  - Instructions, before, after (CPython 3.14): a line written, flushed,
    and read back through a socket file 319,700, 32,400 (15,700);
    `readline` of a socket file 126,477, 2,533 (1,106); `read(5)` 95,641,
    2,436 (1,167); `for line in f`, per line, 127,465, 2,997 (828); `write`
    of a byte 11,631, 2,772 (1,107); a write and a flush 31,968, 17,356
    (9,371); `readline` over a Python `readinto` 274,133, 9,333 (3,532);
    `raw.closed` 6,501, 815 (709); `raw._checkReadable()` 9,985, 3,698
    (2,159); `SimpleQueue.get_nowait` on an empty queue 9,313, 3,578
    (1,699), with an item 1,483, 1,053 (668); `pool.submit(f).result()`
    137,165, 99,693 (48,201); `logger.findCaller()` 8,404, 3,128 (5,324);
    `logger.warning(...)` to a stream 75,988, 63,336 (64,603);
    `memoryview(data)[4:]` 3,554, 1,985 (2,006). On macOS the battery's
    `logging_ops` runs 11 percent fewer instructions and its
    `subprocess_ops` 10 percent fewer.
  - Batch 107 (2026-12-17) came from the suite's `async_tree` benchmark
    and takes the event loop's own work out of Python. A turn of a stock
    loop (`_run_once` of a selector loop whose class keeps the stock
    methods) runs natively: the timers that are due move to the ready
    queue, the selector is polled (`poll` on Linux, `kqueue` on macOS)
    with the timeout the next timer gives, and the ready handles are
    popped and run, each a native call of its callback in its context. The
    turn hands back to the Python loop, at the handle it reached, when a
    signal, a finalizer, or a trace function is pending, when the loop is
    in debug mode, or when a handle or the selector isn't a stock one.
    `call_later`, `call_at`, and `TimerHandle.cancel` are native over the
    same heap, and `run_forever`'s loop is compiled from its first turns,
    where it ran interpreted for some 9,000 of them while the second tier
    waited on an analysis it had already given up.
  - A coroutine awaited by a compiled caller, which runs in the caller's
    native state, now suspends in place when it awaits something that
    isn't done (`await fut`, `await asyncio.sleep(0)`, a lock that is
    held): the caller's activation is kept as it stands and resumed where
    it stopped, where the first such await made every level a registered
    activation and resumed each through the core loop. A native future or
    task finds its state through a word in its instance (the address of
    the state, checked against the class's layout), where each call looked
    it up in a registry by key.
  - Instructions, before, after (CPython 3.14): a turn with one handle
    13,655, 7,517 (12,839); with five 38,346, 27,090 (39,793);
    `call_later` and a cancel 17,090, 7,115 (14,126); `await
    asyncio.sleep(0)` 21,115, 13,069 (16,144); a task made, awaited, and
    done 41,727, 27,662 (35,387); a future set from a callback and awaited
    37,472, 23,918 (30,863); `gather` of ten 236,205, 201,265 (200,921); a
    tree of tasks, per task, 49,918, 41,953 (41,500); the `async_tree`
    benchmark 579.4M, 507.4M (548.5M); the battery's `asyncio_ops` 8
    percent fewer on macOS.
  - Batch 106 (2026-12-17) makes resuming a generator cheaper. A suspended
    generator whose last step ended in compiled code, with nothing about it
    that a resume has to check, is left armed: the next `for` step,
    `next()`, or `send()` goes straight to the native code it stopped in,
    where each resume first tested the generator's state, its frame, its
    exception state, and whether the code still fit. Anything that looks at
    the generator or changes it (`close`, `throw`, `gi_frame`, a collector's
    visit, a trace function) disarms it first, and the next resume makes
    every check again. Items two at a time (`yield a, b` into
    `for a, b in`), `zip` and `enumerate` over a generator, `yield from`,
    and generator expressions inside `sum` and `list` take the same step.
  - The linker's order file was refreshed for code added since the last
    one, which puts what start-up runs on fewer pages: an empty program
    takes 1.3 percent fewer cycles and 4.2 percent less resident memory on
    macOS, and one that imports a dozen modules 1.5 and 3.5 percent.
  - One fix to wrong behavior, older than this batch: `gi_frame` of a
    generator read while it ran was `None` with the second tier off.
  - Instructions per item, before, after (CPython 3.14): a loop over a
    counting generator 332, 189 (224); two nested 550, 354 (392); a
    `yield from` 350, 254 (309); a generator that calls a function 931, 567
    (611); one that walks a linked list 610, 418 (335); a Fibonacci
    generator 636, 444 (653); two values passed on 1,025, 651 (530);
    `next(g)` 943, 726 (932); `g.send(x)` 908, 648 (618); a generator
    expression 568, 377 (334); a `try` in the body 357, 222 (230); pairs
    unpacked by the loop 996, 792 (625); `zip` of two 1,090, 933 (899).
  - Batch 105 (2026-12-17) came from the suite's slowest benchmark,
    `generators_tree`. A recursive generator's walk (`yield from self.left`
    at each node) runs from one loop in compiled code: a `yield from` of a
    fresh generator leaves the running one waiting as the chain's innermost
    level and starts the fresh one in the same native state, and a return
    resumes the level below it past its `SEND`, where each level nested
    another native call and each return left all of them. When a walk is
    drained (`sum(tree)`, `list(tree)`), the consumer's sink takes the items
    where they are yielded, and the walk goes on without a resume. A loop
    that only passes items on (`for x in inner: yield x`), nested to any
    depth, over a generator that makes calls rests while that generator runs
    for the consumer, each item stored in the loops' names on its way out,
    where every level was resumed inside the one above. The levels become
    real activations only if something asks for them (`sys._getframe`, an
    exception, a trace function). A truth test of an instance whose class
    has neither `__bool__` nor `__len__` settles at its site for several
    classes in turn. A walk over a parameter (`for f in fields: yield ...`)
    steps natively from its first item, for tuples and ascending ranges too.
  - A keyword call of a function made anew for each caller (a nested `def`
    or closure called with keywords) is checked against the site's names
    once per code object and then binds in place, where each fresh function
    took the general binder. A method read through an instance whose class
    has a `__getattr__` hook binds from the site's memo, and a class or
    other type object is hashed in place as a dictionary key.
  - Two fixes to wrong behavior, both older than this batch. A property
    site's memo of a pure getter kept the getter's code by address without
    checking that the function still had it, so after `getter.__code__ =
    other` a warm compiled read went on running the old, by then freed,
    code. And an item displaced from a relay loop's name had its `__del__`
    run after the next item had already been handed out.
  - Instructions, before, after (CPython 3.14): a recursive walk of a
    1,023-node tree, per node, summed 3,807, 2,097 (2,479), listed 3,826,
    2,112 (2,470), and looped over 3,776, 2,728 (2,407); a 63-node walk with
    the loop in Python 254,011, 191,677 (118,136); three nested pass-on
    loops over a calling generator 40,079, 23,752 (13,894); a tree whose
    nodes call a method as they yield 383,930, 290,599 (162,969); a ten-item
    generator over a tuple 6,546, 5,648 (3,364); a nested `def` called by
    keyword 3,422, 1,856 (1,425); `d[type(o)]` over a list of objects 9,534,
    8,657 (5,773).
  - Batch 104 (2026-12-17) came from a class-pattern sweep (visitors,
    registries, dispatch tables). An attribute read in an inlined callee
    tries the site's per-class memo and its megamorphic lane as the
    callee's own compiled read does, where any class value or method read
    through instances of two or more classes took the whole miss chain
    (`node._fields` over a syntax tree's node classes, some 2,300
    instructions a read). The megamorphic lane binds a plain method of the
    class to the instance (`f = o.m` over eight classes), from the method
    loads' shared table, where it declined methods and retired. A read
    answered by the method slot's lane also fills the site's per-class
    memo, where a site reading two classes' methods kept walking the chain
    for one of them. A class attribute holding an instance of another class
    whose type has no `__get__` (a registry's `defaultdict`, a compiled
    pattern, an `object()` sentinel) is memoized for the site with that
    class's version, where only an instance of the reading class itself
    was, so `cls.handlers` in a class method took the miss chain. The core
    loop's class cache checks the same version for such a value, so a
    value whose `__class__` is reassigned to a descriptor class is no
    longer served raw by the frame JIT or that cache (tier 2 and one
    interpreter lane still do: a known divergence).
  - Instructions, before, after (CPython 3.14): `n._fields` over a
    fifteen-node walk 37,466, 8,918 (5,543); `getattr(n, f, None)` over
    its fields 55,252, 25,012 (19,115); an inlined read of a class value
    over two classes 1,608, 365 (260) and over eight 2,470, 634 (329);
    `f = o.m` over eight classes 2,987, 792 (470), inlined 2,871, 816
    (488), and over two classes 939, 624; `cls.handlers` holding a
    `defaultdict` 1,522, 979 (1,117); `Reg.handlers` through a global
    1,646, 349 (499); a class method emitting to two handlers 4,090, 3,031
    (2,867); an `ast.NodeVisitor` walk 99,428, 88,837 (70,418).
  - Batch 103 (2026-12-17) came from object-protocol and standard-library
    sweeps. `str(obj)`, `repr(obj)`, `format(obj)`, `f"{obj}"`, `f"{obj!r}"`
    and `"%s" % (obj,)` of an instance whose class keeps `object`'s own
    `__str__` and `__repr__` answer `object.__repr__`'s `<module.Class
    object at 0x...>` in compiled code, from the class's remembered absence
    verdicts, where each took the general call and `str(obj)` registered the
    caller's frame (a class with a built-in base other than `object` is left
    out: `Ellipsis` serves its text outside its class's dictionary).
    `list(obj)` and `tuple(obj)` of an instance whose `__iter__` is a
    generator function of `self` alone, and whose class has no `__len__` or
    `__length_hint__` for the call to ask first, make the generator in place
    and drain it through its fast steps before the frame is registered. A
    compiled caller's construction of a class whose `__init__` has no native
    body yet counts the call toward one as a switched call counts its
    callee: the core loop's construction counted a tenth of the code's
    length, so `threading.Thread.__init__`, `Event.__init__` and
    `Condition.__init__` ran interpreted for some 2,000 constructions. An
    int's plain hexadecimal forms (`x`, `#x`, `X`, `#X`, with at most a `-`
    sign) write their digits into one buffer, where each step of the general
    formatter built a string. A local store over a list of scalars and
    strings (`acc = []` each iteration) frees the old list in place, as a
    store over a string does, where it took the general release. `await obj`
    remembers that `obj`'s class isn't a native `Future`'s, where only a
    positive answer was kept and every other awaitable class looked up
    `__await__` along its MRO at each `await`.
  - Instructions, before, after (CPython 3.14): `str(obj)` of a plain
    instance 7,640, 3,335 (3,607); `repr(obj)` 4,421, 2,224 (2,661);
    `f"{obj}"` 7,266, 2,234 (2,915); `format(obj)` 5,083, 2,313 (3,046);
    `"%s" % (obj,)` 6,717, 2,162 (2,609); `list(v)` of a two-field class
    whose `__iter__` yields its fields 7,497, 3,915 (3,115); `f"{n:#x}"`
    2,105, 1,090 (1,501); `x = []` over nine items 4,367, 3,654 (2,609);
    `await Awaitable()` in a coroutine's loop 4,517, 4,318 (2,735).
  - Batch 102 (2026-12-17) came from two idiom sweeps. A sort whose key is
    a pure-leaf Python function (`sorted(d.items(), key=lambda kv:
    (-kv[1], kv[0]))`, `xs.sort(key=lambda x: -x)`) computes its keys in
    place, with no effect, where only getters, builtins and native halves
    did and any computed key sent the sort to the core loop's keyword
    lane, which registered the caller's frame; a key that declines on any
    item leaves every key to the full sort. `bisect` and `insort` take
    such a key, or a getter, the same way. A sort of tuples whose leading
    columns are plain values, up to one whose ints or strings are all
    distinct, compares natively whatever follows that column:
    `heapq.nlargest(n, xs, key=f)` sorts `(key, order, item)` records
    whose `order` is unique, which declined for any item that wasn't
    plain. `list(g)` of a `groupby` group drains through the general
    drain's own bulk and pure-key steps before the caller's frame is
    registered, where each group registered it. A list of scalars counts
    as an item that dies quietly, as a tuple of them did, so
    `list(chain.from_iterable([[1, 2], [3]]))` and `list(chain([1, 2], (3,
    4)))` over fresh literals copy their items in compiled code.
  - Instructions, before, after (CPython 3.14): `sorted(d.items(),
    key=lambda kv: (-kv[1], kv[0]))` of four pairs 10,824, 7,984 (7,267);
    `sorted(pairs, key=lambda kv: -kv[1])` 6,969, 4,770 (4,705);
    `bisect_left(objs, 2, key=lambda p: p.x)` 4,500, 2,732 (2,815);
    `heapq.nlargest(2, objs, key=lambda p: p.x)` of five 20,174, 18,214
    (14,222); `[(k, len(list(g))) for k, g in groupby(words, key=len)]` of
    eight words 34,165, 26,838 (18,511); `list(chain.from_iterable([[1,
    2], [3], [4, 5]]))` 8,722, 6,701 (4,495); `list(chain([1, 2], (3,
    4)))` 6,120, 4,191 (3,130).
  - Batch 101 (2026-12-16) came from argparse, `shutil`, `glob` and an
    idiom sweep. A call naming more than eight keywords took the generic
    binder at every call, since a site's keyword permutation kept eight
    4-bit slots: argparse's actions pass eleven keywords to
    `Action.__init__` through `super()`, and a ten-field dataclass built
    by keyword paid the same. The permutation now keeps twelve slots in 48
    bits of the site's 16-byte cache entry, its top 16 bits stored above
    the function's 48-bit fingerprint (every user-space address; a wider
    one leaves the site generic). A struct sequence built from a tuple or
    list (`os.terminal_size((80, 24))`, `time.struct_time(t)`) gets a pure
    constructor, so compiled code makes it in place where it registered
    the caller's frame and took the general construction:
    `shutil.get_terminal_size()` builds one on every call. A regular
    expression's `match`, `search` or `fullmatch` whose result only meets
    a truth or `None` test (`if pat.match(s):`, `if pat.search(s) is
    None:`) runs a twin in compiled code that answers `True` or `None`
    without building the match object, which the test dropped at once; the
    frame JIT settles the twin at the call site when the next instruction
    is such a test. `fnmatch.filter` is this shape. `list(map(f, xs))`
    over one list, tuple or range took the general drain under the core
    loop, which registered the caller's frame; compiled code now drains it
    first, the callback settled once (a leaf builtin's half, a getter, a
    partial over a native leaf or a pure-leaf function, or any pure
    callback), and leaves the first item it declines and the rest to the
    general drain. A partial over a native leaf builtin with no stored
    keywords (`partial(operator.add, 1)(2)`) runs that builtin's leaf call
    in place, where the call went through the instance's native `__call__`
    and the general call.
  - Instructions, before, after (CPython 3.14): a ten-keyword call 4,009,
    512 (1,975); a ten-field dataclass by keyword 7,562, 4,260 (9,435);
    `argparse._StoreAction(...)`, whose initializer passes eleven keywords
    on, 9,724, 7,650 (7,199); `add_argument("--count", type=int,
    default=1)` 41,975, 38,764 (36,560); `os.terminal_size((80, 24))`
    4,294, 2,569 (2,012); `shutil.get_terminal_size()` 44,595, 39,316
    (24,680); `fnmatch.filter(names, "*.py")` over 180 names 400,319,
    262,651 (313,179); `if pat.match(w):` over seven words 12,770, 10,514
    (10,536); `if pat.search(w) is None:` 15,816, 13,132 (11,770);
    `partial(add, 1)(2)` of a fresh partial 4,614, 3,032 (2,123);
    `list(map(abs, xs))` of six items 5,622, 4,402 (3,051); `list(map(f,
    xs))` of a Python function 7,203, 5,780 (5,303);
    `list(map(partial(add, 1), xs))` 7,742, 5,563 (4,127); a map over a
    partial of a Python function 8,985, 6,878 (6,101).
  - Batch 100 (2026-12-16) took on the cost of catching an exception in a
    compiled callee. A non-blind `except` clause registered the callee and
    every caller waiting on it with the core loop, since the traceback
    entry needed the activation's spine shell, and each registered
    activation then returned through the general path: a clause with one
    call in it ran 2.3x CPython. The catch now records a pending entry
    that waits on the activation. The activation registers, and the entry
    gets its shell, only if something asks for the entry's frame
    (`tb_frame`, `sys._getframe`, `traceback.format_exc()` in the handler)
    or the entry outlives the activation's return; otherwise it returns
    cleanly. pathlib's `try: return self._tail_cached` / `except
    AttributeError:` is this shape, as is `contextlib.suppress`. A callee
    whose handler raises anew (`raise KeyError(key) from None`) leaves
    through the unseen unwinding, its departed shell taking the pending
    entries, and a caller waiting on such a shell returns cleanly once
    nothing else holds it. A failing `int(text)` raises in place, where it
    left compiled code, and `list(csv.reader(rows))` reads its records
    before the caller's frame is registered.
  - Instructions, before, after (CPython 3.14): `try: d["a"]` / `except
    KeyError: h()` 5,972, 3,507 (2,563); the same two calls down 9,098,
    3,726 (3,097); `except KeyError as e` 6,035, 3,574 (2,422);
    `contextlib.suppress(KeyError)` 9,218, 6,747 (5,180); a property's
    miss-then-fill 9,590, 6,081 (5,423); a mapping's `get` over a
    `__getitem__` that raises anew in its handler 13,233, 9,992 (5,284);
    `PurePosixPath(p).suffixes` 25,546, 20,358 (19,777); `int("x1")`
    caught 10,750, 5,314 (7,557); `list(csv.reader(rows))` of two rows
    9,166, 7,741 (7,514).
  - Batch 99 (2026-12-16) came from a 64-case idiom sweep. An
    attribute read straight off a call's fresh result (`P(i).a`,
    `Slots(1, 2).a`) holds the receiver's last reference, so compiled
    code's in-place read gave up and took the general read; it now
    keeps the field and releases the receiver itself (a `__del__` or
    weak reference callback still runs before the next statement). A
    `types.SimpleNamespace` holding only scalars defers its tracking
    with the collector as a dict of scalars does, where each one was
    registered at birth and removed at death (`gc.is_tracked` still
    answers as CPython's).
  - Instructions, before, after (CPython 3.14):
    `types.SimpleNamespace(a=1).a` 2,673, 2,084 (2,213);
    `Slots(1, 2).a` of a slotted class 2,135, 1,870 (1,489); a
    subclass's `super().__init__` then a field read 2,501, 2,299
    (2,158).
  - Batch 98 (2026-12-16) came from a 56-case stdlib sweep. A
    generator body with `yield from xs` never took a fast step, since
    the step had no `SEND`: a body that delegates to a list, tuple or
    range now steps its cursor in place, and a body whose delegate
    turns out to be a generator or anything else goes back to the
    general loop for good. (A delegation to a call's result, `yield
    from k.walk()`, stays there from the start, as it did.)
    `list(compress(xs, sel))` and the other itertools objects without
    a bulk drain of their own collect through their pure steps before
    the caller's frame is registered, where they went through the
    general collection. `d.extend(xs)` of a deque gets a fast half for
    lists and tuples, which compiled code calls in place.
  - Instructions, before, after (CPython 3.14): `list(g)` of a
    generator that runs `yield from xs; return` over a three-item list
    6,314, 4,421 (3,297); `list(compress(xs, sel))` of six items 6,777,
    4,817 (3,434); `d.extend(xs)` of a three-item list 2,141, 1,539
    (1,429).
  - Batch 97 (2026-12-16) came from the rest of the keyword sweep.
    `defaultdict(int, a=1)` took the general construction, where its
    positional form built in place: the class's pure constructor now
    takes keywords, stored after any mapping's items as
    `dict.__init__` stores them. `math.prod(xs, start=2)` gets a
    keyword fast half; `math.sumprod` gets a fast half for lists and
    tuples of plain numbers (it had none, so `statistics.fmean(xs,
    weights)` paid a general call for it); and `math.fsum` of ints that
    are each exact as a double sums them exactly and rounds once. The
    frame JIT's in-line keyword entry declined a callee with cells of
    its own (a parameter a nested function reads, as in
    `Template.safe_substitute` and `celled(a, b=1)`), which the
    positional entry makes fresh; it now makes them too. `b.split(sep,
    n)` of bytes cuts the pieces straight from the slice, where it went
    through the general argument parse and copied each piece twice.
  - Instructions, before, after (CPython 3.14):
    `defaultdict(int, a=1)` 9,007, 2,314 (2,380); `prod(xs, start=2)`
    6,305, 1,059 (1,473); `sumprod(xs, w)` 2,514, 721 (1,745);
    `fsum([1, 1, 1, 1])` 914, 602 (1,257); `fmean(xs, w)` 4,833, 2,329
    (3,899); `fmean(xs, weights=w)` 5,399, 3,730 (4,075); a keyword
    call of a function with a cell 2,318, 1,558 (1,190); `b.split(b"
    ", 1)` 1,869, 1,163 (1,286); `b.split(sep=b" ", maxsplit=1)`
    2,441, 1,730 (1,525).
  - Batch 96 (2026-12-16) came from a scan of the sweeps' compiled-code
    exits and a 46-case sweep of keyword and constructor calls. The
    native `itertools` constructors declined any keyword that names a
    positional parameter, so `combinations(xs, r=2)`, `permutations(xs,
    r=2)`, `accumulate(xs, func=f)`, `count(step=2)`, `repeat(x,
    times=3)` and `batched(xs, n=2)` ran the classes' Python `__new__`;
    those keywords now move into their places first, as the argument
    parser binds them, and `batched` takes `strict` (anything unusual
    still goes to `__new__`). The pure constructor takes a short `range`
    as a pool, where `product(range(3), ...)` registered the caller's
    frame. `pow(b, e, mod=m)`, `sum(xs, start=s)`, `math.isclose(a, b,
    rel_tol=t)` and `struct.unpack_from(fmt, buf, offset=k)` get keyword
    fast halves (the last called its Python fallback for any keyword).
    `list(map(f, xs, ys))` and `list(starmap(f, pairs))` of a native
    callback drain ahead of the frame's registration, and `list(reversed(
    xs))` of an exact list copies the items in reverse, where it stepped
    the cursor through the general collection. A fix found on the way: a
    two-source `map` whose first source ended in a bulk drain (`list(map(
    f, it, ys))`) left that iterator unexhausted, so it saw items appended
    later. `bisect` takes any builtin key whose leaf half only reads its
    argument (`key=abs`, `key=str.lower`), where only `len` was taken.
  - CI's scikit-learn row had failed since 2026-12-12 with "lru_cache has
    inconsistent private recency data", raised in joblib's worker
    threads by `inspect.getattr_static`'s cache of weak-reference
    tuples. The `weakref.ref`, `ProxyType` and `CallableProxyType`
    classes were built once per thread, so another thread's
    `weakref.ref(x)` was a second reference of a class that wasn't
    `weakref.ref` (`isinstance(r, weakref.ref)` was false there). The
    classes are now the process's, and an `lru_cache` whose native table
    meets two keys only Python's `==` can settle moves to its fallback
    instead of raising.
  - Instructions, before, after (CPython 3.14):
    `combinations(xs, r=2)` 19,233, 2,881 (2,181); `accumulate(xs,
    func=mul)` 18,684, 2,902 (2,112); `batched(xs, n=2)` 26,240, 5,158
    (3,535); `product(r, repeat=2)` 7,976, 3,248 (3,320); `product(r, r)`
    5,855, 3,743 (2,712); `pow(3, 4, mod=5)` 4,162, 1,059 (1,272);
    `isclose(..., rel_tol=1e-6)` 2,335, 1,020 (992); `unpack_from(...,
    offset=0)` 6,169, 1,533 (1,728); `sum(xs, start=10)` 2,355, 943
    (1,368); `list(map(add, a, b))` 5,791, 4,049 (2,863);
    `list(starmap(add, ps))` 6,043, 3,988 (2,731); `list(reversed(xs))`
    3,797, 2,337 (2,264); `bisect_left(xs, 3, key=abs)` 4,088, 2,205
    (1,904).
  - Batch 95 (2026-12-16) came from a 42-case sweep of idioms the earlier
    sweeps missed (`total_ordering`, `super()` chains, `enum.Flag`,
    `contextlib`, `heapq`, `copy`, `string.Template`) and a look at the
    built-in attribute functions. `x in xs` of a list or tuple whose
    items have a Python `__eq__` (the native tests decline) registered
    the caller's frame and ran the full protocol for each item; it now
    compares each item in place when its class's `__eq__` is a warm pure
    leaf answering a bool, an item first as CPython's `list_contains`
    compares, and a native item against an instance by the instance's
    reflected method. Instructions, before, after (CPython 3.14): a hit
    in a three-item list 5,186, 3,682 (3,108); a miss in it 5,247, 3,687
    (3,112); `3 in xs` 6,058, 3,542 (3,231); an instance in a list of
    ints 9,642, 3,639 (3,328).
  - `delattr(obj, name)` and `del obj.name` of a class that keeps
    `object.__delattr__` ran it through a lookup and a general call,
    with a new string for the name; a memo of the class's `__delattr__`
    (kept by its attribute version) now sends them to the generic
    delete at once: `p.z = 1; delattr(p, "z")` 2,222, 1,538 (987).
    `"".join(reversed(s))` left compiled code's join kernel, which took
    only lists and tuples, though the join reads a reversed snapshot of
    strings natively: 4,432, 2,982 (2,940).
  - `queue.SimpleQueue`'s native `put` and `get` get fast halves, which
    compiled code calls in place: the item appended, or the waiting item
    popped, when no getter holds the wake gate, where each call went
    through the general native lane. `q.put(1); q.get()` 2,122, 1,415
    (953). A thread's start and join reads 1.98 at steady state, spread
    over `Thread.__init__`'s stores and the new thread's interpreter
    setup (a known gap); `with cond: cond.notify()` reads 1.47, spread
    over the inlined calls and `__exit__(*args)`.
  - A sweep of `inspect` and `typing` pieces (the battery's
    `inspect_typing_ops` reads 1.48 in whole-process instructions) found
    that `G[int]` of a `typing.Generic` subclass left compiled code at
    its `BINARY_SUBSCR` on every call: a class's subscript had no lane
    for a `__class_getitem__` written in Python. A class whose metaclass
    is `type` now calls that function directly as `f(cls, key)`, as the
    interpreter does: 10,555, 7,059 (7,056). `typing.List[int]` (1.28)
    and `get_type_hints` (1.33) are spread over `_tp_cache`'s wrapper
    call and typing's own code.
  - Left: the chained-exception row (`raise ValueError from e` inside an
    `except ... as e`, 2.81) and `contextlib.suppress` (1.57) are spread
    over the raise, the catch's frame registration and the context
    manager's framed `__init__`; `list()` of `itertools.chain`, `zip(*)`,
    `accumulate` and `enumerate(s, 1)` at 1.23 to 1.29 over the call,
    the drain and the allocation; `setattr(p, k, v)` over a loop of
    names at 1.28, spread over the store verdict's name hash and the
    split-key probe.
  - Batch 94 (2026-12-16) came from a 40-case sweep of class idioms, a
    27-case sweep of small algorithms and a look at generator
    expressions. A `str` subclass's concatenation with a `str`
    (`st.upper() + st`) now takes the payload lane compiled code's
    `h_binop` already had for lists and tuples, and a slice of a `str`,
    `list` or `tuple` subclass whose `__getitem__` is the base's slices
    the payload, where the slice read the class's dictionary first.
    Instructions, before, after (CPython 3.14): `st.upper() + st` 4,012,
    1,881 (1,417); a list subclass's slice 1,585, 1,132 (902); a `str`
    subclass's 1,318, 871 (774); a tuple subclass's 1,310, 859 (796).
    A list or tuple subclass's explicit `xs.__getitem__(i)`, left from
    batch 93, now reads the payload's item in place when the class keeps
    its base's method: 1,399, 799 (767).
  - `math.gcd` gets a fast half for machine ints, so `reduce(math.gcd,
    xs)` calls it in place: `math.gcd(a, b)` 698, 605 (818); over five
    ints 3,805, 2,720 (2,514). `sum()` of a deque of ints or floats adds
    its items where they are, as it adds a list's: a windowed sum over a
    `deque(maxlen=...)` 210,732, 171,134 (154,082); five floats 2,154,
    1,567 (1,767); twenty ints 2,315, 1,764 (2,405).
  - A slice store with a step (`xs[::4] = [0] * 5`, a sieve's
    `flags[i*i::i] = ...`) of a list or tuple of plain values replaces
    the items in place, where it went through the general slice
    assignment: 6,262, 2,057 (1,747); a sieve to 10,000 142,420, 107,680
    (116,286).
  - `list(x + 1 for x in t)` in compiled code registered the caller's
    frame and called `list` through the general lane, where `tuple(...)`
    of the same generator expression drained its fast steps in place.
    Both now drain a fresh generator only the call holds before the
    frame is registered; steps that stop short (a call in the body) hand
    what they took to the lane, which resumes the rest: 4,897, 3,675
    (3,914).
  - Batch 93 (2026-12-16) came from a 43-case idiom sweep and a 66-case
    sweep of explicit dunder calls and operators on built-in values and
    their subclasses. A method load of a native dunder compiled code
    didn't know left the native code at the load on every pass: a dict
    subclass's `d.__setitem__(k, v)` or `d.__getitem__(k)` (the class
    lookup found the base's binding builtin, which `h_load_method` had no
    arm for), and an exact list's or tuple's `xs.__getitem__(i)` (the
    builtin value arm read only the leaf method table, which holds no
    dunders). Both now take the type's own method, the site keeping it
    by class version or value kind (not a method only the interpreter
    calls, such as an iterator's `__reduce__`, nor one a `super()` proxy
    finds). Instructions, before, after (CPython
    3.14): a dict subclass's `__setitem__` 5,036, 519 (1,069); its
    `__getitem__` 5,362, 449 (585); a list's `__getitem__` 5,587, 500
    (748); a tuple's 5,276, 498 (1,100).
  - A set, frozenset or dict subclass's operator went through the generic
    dunder call, and compiled code left at the `BINARY_OP`: a class that
    keeps its base's `__iter__` and the operator's forward and reflected
    methods (a verdict per class version and operator) now combines as
    its payload does, a plain set, frozenset or dict, as CPython's
    `set_or` (`make_new_set_basetype`) and `dict_or` (`PyDict_Copy`)
    answer. `h_binop` takes it when the keys compare natively; otherwise
    the frame settles and the operation runs in place, since a key's
    `__eq__` may run. `S(xs) | ys` 6,088, 1,742 (1,351); `&` 5,924, 1,702
    (1,311); `-` 5,581, 1,472 (1,111); a frozenset subclass's `|` 6,064,
    1,688 (1,388); `D(m) | d` 4,839, 1,627 (1,248).
  - Writing the tests turned up an older bug: a key whose `__eq__` raised
    made 22 set and dict operations call it and then carry on, the error
    left parked in the key-comparison state (`|`, `&`, `-`, `^` and their
    in-place forms, `union` and the other set methods, set `==` and `<=`,
    dict `|` and `{**a, **b}`), where CPython raises from all of them.
    Each now runs under `key_cmp_scope`, after its pure attempt, as
    `set.add` did. A symmetric difference still calls `__eq__` twice more
    after the failing call before raising. Left: `{} | k` of a dict
    subclass with its own `keys` and `__iter__` reads the payload, where
    CPython's merge calls `keys()` (older, and rare); `sorted(words,
    key=lambda w: (len(w), w))` at 1.22, spread
    over the compiled leaf's entry (268 instructions of its own per key)
    and the tuple build.
  - Batch 92 (2026-12-16) came from a sweep of 63 standard-library module
    operations and a survey of which instructions keep the stdlib's 741
    generators off fast steps (the generator's native body run without a
    switch). A `raise` was one: a body with a check that raises (an
    argument check before its loop, a bound inside it) took the lazy
    resume on every item, and one whose check sits before the first
    `yield` took it on every first resume. `RAISE_VARARGS` now joins the
    instructions a fast step admits: without a running activation
    `h_raise` leaves the raise untouched, so a step that reaches it stops
    there and the general resume raises. Instructions, before, after
    (CPython 3.14): `list()` of a ten-item generator whose loop checks
    and raises 6,703, 5,563 (5,868); a `for` loop over it 10,245, 7,777
    (4,410); `list()` of a three-item bit walk with an argument check
    before its loop 4,712, 3,788 (3,427). The rest of the sweep reads
    1.0 to 1.4 at steady state; its worst rows came from warm-up (a
    dataclass with a `default_factory` field reads 1.74 over 3,000 calls
    but 1.34 from 30,000, when its leaf plan has compiled) or from
    costs already recorded as flat (a three-generator chain behind
    `list(flag)` 2.21, `heapq.merge` 1.94, generator creation 2.0, and
    frame registration behind `except ... as e` when `e` is used, 2.06).
    Store instructions (`STORE_ATTR`, `STORE_SUBSCR`) admitted the same
    way made no difference and were left out. The sweep's `groupby` row
    led to `list(g)` of a group whose key reads one part of each item
    (`key=itemgetter(0)`, `attrgetter("x")`, `lambda t: t[0]`): it missed
    the whole-group drain, which took only groups without a key, and went
    through `list()`'s general collection, the key resolved and called
    for each item. The drain now scans the rest of such a group over a
    list or tuple cursor, reading each key as the part it names and
    comparing it natively, and takes the group at once, leaving the next
    group's first item current as CPython's step does; a key read that
    needs the full call, a key that compares by running code or an end
    whose release could run code leaves the group, untouched, to the
    general path. `[(k, list(g)) for k, g in groupby(pairs,
    key=itemgetter(0))]` over six pairs in three groups went from 17,604
    to 12,574 instructions (CPython 9,053), and with `key=lambda t: t[0]`
    from 17,879 to 12,928 (CPython 11,810). A filtered `warnings.warn`
    read the 3.14 `_warnings_context` variable on every call by loading
    its `get` method and calling it through the general call, where C's
    `_warnings` reads it with `PyContextVar_Get`; an exact `ContextVar`
    is now read natively (`warn("x", DeprecationWarning)` under
    `simplefilter("ignore")` 6,463 to 5,042 instructions, CPython 4,699;
    with `stacklevel=2` 7,381 to 5,958, CPython 6,250).
  - Batch 90 (2026-12-16) came from the event loop's turn and a sweep of
    standard-library helpers. `select.poll` kept its registrations in a
    table hashed with SipHash and its handle in the instance's
    `__dict__`, which made the dict non-split, so each `p.poll` method
    load missed its cache; the table now hashes with FxHash and the
    handle sits in a hidden slot. A `poll()` with a zero timeout, which
    an event loop makes on every turn with callbacks ready, runs its one
    non-blocking call without releasing the GIL while no thread waits
    for it, and skips the deadline arithmetic. Compiled code's `await`
    of a native future or task takes its iterator directly, and the
    `SEND` after it steps that iterator in place. A comparison's result
    used as an operand (`a | (a*a*m != n)`, `statistics`' integer
    square root) sent the frame JIT's code to the interpreter, since a
    statically known `bool` operand always exited; it now counts as its
    int value, and `bool & bool` and its kin compute a `bool` in line,
    in the helper behind them and on tier 2's typed lanes, which had
    run them as generic operations. And `for a, b in map(f, xs)` tried
    every pair lane (`zip`, `enumerate`, `groupby`, generators) at each
    step before the map's own step; a map or starmap now goes to it at
    once. Making an event loop was 2.1 times CPython's cost. A poll
    object's `__del__`, which only drops its registration, made each
    `select.poll()` run a finalizer; its release now drops the
    registration and skips it. `select.poll`, `socket.socketpair`,
    `time.get_clock_info`, `os.pidfd_open` and `sys.is_finalizing` join
    the natives compiled code calls in place,
    as does a native `__init__` that takes keywords called unbound
    (`socket.socket`'s own `__init__` calls `_socket.socket`'s). A
    socket's attributes are stored and read under interned keys, its
    methods check their receiver's class by pointer without cloning it,
    and the socket registry hashes with FxHash. A closed socket whose
    class keeps the native `__del__` dies without queueing it, as poll
    objects now do; that finalizer did nothing for a closed socket but
    cost about 1,500 instructions to run. And
    `os.pidfd_open` exists on Linux, as in CPython, so asyncio's loops
    there watch child processes through pidfds rather than a thread per
    child. A Unix loop's `close()` moves its loop over signal handlers
    into a helper: called once per loop, with no handlers to remove, its
    body otherwise ran interpreted for thousands of calls, its loop
    holding it back from the frame JIT. Three bugs surfaced along the
    way. A zero timeout's single
    pass retried on an error, so a kqueue applied its changes twice and
    reported no error for a bad descriptor. And a `throw()` into a
    delegating generator or coroutine (cancelling a task that awaits)
    pushed the outer frame's shell without first giving shells to the
    callers waiting on a native call (`Context.run`), so a stack walk
    during the throw put theirs above it and the pop took a caller's;
    `traceback.clear_frames` then wiped the running caller's locals.
    And `os.fork()` could copy the allocator's arena lock while the
    frame JIT's worker held it, mid-compile, so the child's first fresh
    page waited forever (a forkserver's child hung in about one run of
    `test_multiprocessing_forkserver.test_misc` in three); the batch only
    moved which code compiled there, and when. Now `os.fork()` lets the
    compiles already handed over finish, keeps the worker from its next
    step until the fork is done, and gives up waiting after two seconds.
    Instructions, before, after (CPython 3.14): `p.poll(0)` 3,131,
    1,260 (1,162); `PollSelector.select(0)` 4,826, 2,954 (2,579);
    `await asyncio.sleep(0)` 22,807, 20,996 (16,148); `create_task()`
    and its await 46,760, 41,670 (35,390); `gather` of ten coroutines
    149,190, 142,070 (119,720); `a | (a*a*m != n)` in a function 3,208,
    1,701 (1,869); `t & u` of two bool locals 649, 216 (279) in the
    frame JIT's code; `for a, b in map(f, xs)` over ten items 19,834,
    16,984 (9,431); `statistics.stdev` of ten ints 156,260, 151,926
    (130,376); `select.poll()` 8,358, 1,722 (974); a socket's creation
    and close 17,668, 8,686 (4,096); `socketpair()` and closing both
    18,416, 8,867 (4,239); `asyncio.new_event_loop().close()` 187,185,
    123,427 (87,960); `asyncio.run()` of an empty coroutine 484,602,
    414,573 (282,822).
  - Batch 89 (2026-12-16) came from `asyncio` sweeps. A compiled
    caller's await of a coroutine function runs the body on the frame
    JIT's code in place, but it refused a body with a loop that doesn't
    yield, a rule the generator resumes keep for tier 2's sake. Such a
    body (`asyncio.timeouts.Timeout.__aexit__`, whose loop over an
    exception group's members seldom runs) was made a coroutine and
    stepped instead, leaving native code at its return on every
    `async with timeout(...)`; the await now runs it. `get_running_loop`
    and `_get_running_loop`, which read a thread-local, join the natives
    compiled code calls in place. A class with `object`'s `__new__` and a
    native `__init__` (`asyncio.Future`, `asyncio.Task`,
    `decimal.Context`, `ElementTree.Element`) called with keywords takes
    the keyword lane, which allocates the instance and calls the
    `__init__`'s keyword half directly, where compiled code left it to
    the interpreter. `Future()` and `Task()` raise CPython's argument
    errors, worded and ordered as its argument parser does, and `Task()`
    takes `coro` by keyword. And a `for` loop over a deque builds the
    native iterator directly, or an exhausted one for an empty deque.
    Instructions, before, after (CPython 3.14): `await wait_for(c(), 1)`
    48,250, 29,460 (23,220); an awaited `async with` whose `__aexit__`
    has a loop that doesn't run 10,621, 3,433 (3,758); `create_task()`
    and its await 52,780, 46,730 (35,390); an `Event` set, wait and
    clear 3,812, 2,557 (2,462); `Future(loop=loop)` 6,993, 4,504 (2,319);
    a loop over an empty deque 1,816, 561 (614).
  - Batch 88 (2026-12-16) came from the big-int operations in the
    everyday battery's `bigint_ops` case. Compiled code left a unary
    `-`, `+` or `~` of a big int to the interpreter, since its inline
    arms take only small ints and floats; a site that has seen a big int
    or a complex now computes the operation in a helper call, and takes
    small ints and floats there too when the site mixes them. `abs()` of
    a big int joins its leaf half, handing back the same object when the
    value is already positive, as CPython's `long_abs` does. A big int's
    floor division or modulo by a machine int of up to 32 bits divides
    the magnitude's copy by the single digit in place, and finds the
    remainder a 32-bit digit at a time, where promoting the divisor ran
    the general signed division over two more copies. `hex()` and
    `bin()` of a big int write each limb's digits straight into a
    presized buffer, and `oct()` streams the limbs through a bit
    accumulator, where the formatter made a byte for each digit and
    mapped them into a string after. And `str()` and `repr()` of a big
    int write its base-`10**9` digits in pairs from a table and skip the
    scan for bridged surrogates, its text being ASCII. Instructions,
    before, after (CPython 3.14), for a 634-bit value: `-n` 1,323, 516
    (470); `~n` 1,388, 590 (662); `+n` 1,072, 207 (264); `abs(n)` 1,443,
    621 (530); `n % 1000007` 1,063, 747 (646); `n // 7` 1,224, 927 (864);
    `hex(n)` 4,112, 2,403 (2,737); `bin(n)` 11,152, 6,596 (5,830);
    `oct(n)` 6,931, 5,169 (3,282); `str(n)` 9,563, 6,941 (7,479).
  - Batch 87 (2026-12-16) came from sweeps of regular expression shapes,
    hashing, serialization and numeric modules. In the regular
    expression engine, a case-insensitive set repeated (`[a-z]+` under
    `re.I`, `string.Template`'s identifier) counts its run with the set's
    table, where each character matched the item whole, and a plain set's
    run fetches the table once. A capturing group inside a repeat keeps
    its saved marks in place, where each repetition allocated a vector
    for them. A search past a zero-width assertion (`\b`, `\B`, `$`)
    skips positions where the consuming op after it can't start, as it
    already did for patterns starting with that op (a start anchor keeps
    its single attempt). And each alternation gets a table of the
    characters its alternatives can start with, so a position none of
    them can start at is rejected without walking them. `blake2b()` and
    `blake2s()` without parameters copy a default state, and every
    hasher finds its handle at the position it was last found. The
    hashlib constructors refuse `None` data and name it as CPython does.
    A `csv.writer` sizes each record before writing its fields, and keeps
    its own fields in the split layout, so `w.writerow` loads hit their
    caches. And `cmath`'s unary functions get fast halves, called in
    place as `math`'s are. Instructions, before, after (CPython 3.14):
    `re.match(r"(?a:[_a-z][_a-z0-9]*)", s, re.I)` of a 12-character
    identifier 3,884, 2,179 (3,171), and without `re.I` 2,549, 2,117
    (2,015); `(abc)+` over 120 characters 20,270, 18,930 (11,161);
    `findall` of `\b(?:fox|dog|cat)\b` over 180 characters 59,741,
    24,781 (47,028); a search for `\ba` in 1,000 characters 174,896,
    114,768 (174,662), and for `(?m)^a` 129,879, 92,266 (80,645);
    `blake2b(b)` of 16 bytes 9,027, 8,157 (3,087); `md5.update` of 16
    bytes 1,004, 887 (722); a `csv.writer` row of four strings 634, 487
    (416); `cmath.sqrt` 897, 634 (637).
    Still slow: a group repeated with an alternation inside (`(a|b|c)*`)
    at 1.6x, the engine's per-op dispatch; `statistics.mean` of ints at
    1.5x, flat over `groupby`, a `map` callback and a dict update per
    value; small BLAKE2 hashes at 2.6x, building a Python-level instance;
    and `log.info` at 1.3x and pathlib's derived parts at 1.3x, both flat.
  - Batch 86 (2026-12-16) came from the rest of the second scaling sweep
    and a third of 60 operations over modules the first two didn't
    cover. `WeakSet.discard` and `remove` find the member by its
    referent natively, as `add` and `in` do, where each made a
    reference to compare. Native methods that read an instance's own
    fields (`SimpleQueue`'s, a `tee` branch's) read the split layout
    without a borrow's bookkeeping, through an inlined memo.
    `bytes.replace` and `bytes.split` search with one searcher for the
    whole haystack, where each match built one once the rest passed 256
    bytes. Sorts by a key that yields ints or strs use a stable sort,
    which finds presorted runs as CPython's does and makes fewer
    comparisons, so no tie-break by place is needed. `lower()` and
    `upper()` of an ASCII `str` of 2 to 16 bytes map eight bytes at a
    time. `str.split(sep)` of a line longer than 64 bytes walks its
    separators a 64-byte window at a time while they come close
    together. `int.bit_count()` of a big int counts its magnitude's
    words in place, where it serialized a copy. `list()` and `sum()` of
    a one-dimensional `memoryview` read its elements under one borrow,
    where each element made a vector of the strides, and drain them
    with no iterator stepped. `Counter.elements()` and
    `chain.from_iterable(starmap(repeat, pairs))` drain in one pass
    while nothing else holds the inner iterators. Two items views
    compare (`a.items() == b.items()`, `<=`) by looking each entry up
    in the other dict and comparing values in place, with no pair
    built. And `str.encode("latin-1")` writes into presized room,
    testing for ASCII once per eight bytes. Instructions, before, after
    (CPython 3.14): `WeakSet.add` and `discard` of one object 10,057,
    4,392 (3,786); `SimpleQueue.put` and `get` 2,215, 1,882 (680); two
    `tee` branches over `range(200)` drained 205,620, 190,019 (50,317);
    `bytes.replace(b"ab", b"xyz")` over 1,000 bytes 127,673, 67,158
    (54,198); `sorted()` of 200 words by `str.lower` with presorted
    runs 182,930, 143,009 (118,425), and of the words shuffled,
    reversed, 194,194, 182,764 (194,211); `s.split(",", 10)` of an
    800-character line 2,889, 2,284 (2,358), and its full split 56,051,
    47,024 (52,960); `bit_count()` of 499 big ints 718,234, 242,269
    (257,030); `list(memoryview(b).cast("i"))` of 300 ints 165,161,
    26,983 (32,786), and `sum()` of it 186,295, 31,663 (38,443);
    `list(c.elements())` of a 100-key `Counter` 443,290, 45,087
    (122,219); `d.items() == d.items()` of 200 entries 88,543, 25,247
    (57,671); `encode("latin-1")` of 2,048 characters, half above 127,
    40,291, 25,685 (1,638).
    Still slow: a generator raising out of a `for` loop at 3.1x (the
    general unwinding through two activations; raising out of a
    function is at parity); UTF-16 at 2.7x to 3.4x and Latin-1 decoding
    at 5.7x (the text is UTF-8 inside, so each character is converted);
    `sum()` of `Decimal`s at 2x (each addition's signal bookkeeping);
    and `pattern.match(s).groups()` at 1.4x, spread over the match.
  - Batch 85 (2026-12-15) came from sweeps of library idioms and a
    second scaling sweep of 75 operations at two sizes. An
    `OrderedDict.move_to_end(k, last=False)` loop moved every key ahead
    of the one it moved: a table that makes such moves keeps a run of
    tombstones at the front of its entries, half as many as its keys,
    and a move fills the last of them, so no other entry moves (the run
    is made again in one pass once used up). The leaf plans take bool
    operands in arithmetic (a comparator's `(a > b) - (a < b)` under
    `cmp_to_key`), where they declined and the callback ran its full
    call. `object.__getattribute__(obj, "__dict__")` answers with the
    instance's own dict where its class keeps the default member
    (`inspect.getattr_static`'s `_check_instance`, behind every
    `isinstance` against a runtime-checkable protocol). A loop over a
    two-source `zip_longest` takes its pairs in place past the end of
    the shorter source too, beside the fill value. Two plain weak
    references compare natively as set and dict keys when their
    referents compare natively (a `WeakSet`'s probe and member), where
    each comparison was a full `==`. `set()` and `frozenset()` of a
    list of tuples of scalars build in one native pass, as of scalars.
    `list(reversed(od))` and `list(od)` of an `OrderedDict` copy its
    keys at once while its order is unchanged. And
    `_thread._ThreadHandle()` joins the natives compiled code calls in
    place (`threading.Thread.__init__`). Instructions, before, after
    (CPython 3.14): `move_to_end(k, last=False)` over every key of a
    10,000-key `OrderedDict` about 227,000 a move, 1,489 (1,251), and
    of a 100-key one 4,629, 1,491 (1,028); `sorted()` of eight ints by
    `cmp_to_key` with that comparator 34,934, 12,750 (19,168);
    `isinstance` against a protocol with a data member 72,644, 54,362
    (24,026), and against a method-only one, missing, 46,627, 35,993
    (24,078); a loop over `zip_longest` of 100 and 150 items 84,299,
    50,759 (37,661); `WeakSet.add` and `discard` of one object 14,069,
    10,057 (3,786); `set()` of 200 pairs 91,478, 60,485 (34,167), and
    `frozenset()` 88,721, 52,924 (34,171); `list(reversed(od))` of 200
    keys 85,965, 27,411 (47,424); `threading.Thread()` 36,014, 31,546
    (21,281).
    Still slow: `itertools.tee` branches at 4.3x (each step reads the
    branch's `_core` and tries six other iterator kinds first);
    `SimpleQueue.put` and `get` at 3.3x (a Python class whose native
    methods read its fields each call); and `raise ... from e` inside a
    handler at 2.3x, flat across the raise, catch and chaining.
  - Batch 84 (2026-12-15) came from breakdowns of the `typing`,
    `inspect` and `argparse` battery cases and a 63-case sweep of call
    shapes, run both interpreted and compiled. A `__getitem__` with a
    star parameter, keyword-only parameters with defaults or `**kwargs`
    (`typing`'s `_SpecialForm.__getitem__(self, *args)` behind
    `List[int]`) evaluates in place as a plain one does, its parameters
    bound as a call binds them. A forwarder's `f(*args, **kwds)` call of
    an `lru_cache` wrapper with an empty or absent mapping answers a
    cached hit natively, where the interpreter made the full call.
    `a == b` where `b`'s class is a subclass of `a`'s that defines the
    comparison asks the subclass first, as CPython does, in the
    interpreter and compiled code, where it fell to the general
    protocol; and an `__eq__` that answers `NotImplemented` against an
    int, float, str, bool or `None` settles `==` and `!=` by identity at
    once. A descriptor written in Python whose `__get__` is a warm pure
    leaf evaluates in place for an instance read in the interpreter and
    for a class read (`Host.attr`) in compiled code, where the class
    read left compiled code each time. `list(x)` and `tuple(x)` of an
    instance whose `__iter__` (and any `__len__`) is a pure leaf
    returning a builtin iterator drain it in place in compiled code,
    where the frame was registered for the core loop's lane.
    Instructions, before, after (CPython 3.14): an interpreted
    `__getitem__(self, *args)` call 7,973, 3,713 (1,247), compiled
    2,383, 1,933 (1,306); `typing.List[int]` over its first 400 calls
    14,890, 8,806 (2,815); an interpreted `fwd(*args, **kwds)` of a
    cached function 7,169, 4,375 (2,013); `p == q` with `q` a subclass's
    instance 5,112, 918 (1,015), interpreted 4,187, 2,008; `r == 1`
    through an `__eq__` answering `NotImplemented` 2,348, 1,434 (1,484);
    an interpreted descriptor read 4,934, 3,796 (1,198); a compiled
    class-level descriptor read 4,471, 1,171 (1,163); `list(p)` of an
    instance over a two-item tuple 4,620, 3,465 (2,474). The
    `inspect_typing_ops` battery case went from 259M to 254M
    instructions.
    Still slow: `inspect.signature()`, `get_type_hints()` and
    `getmembers()` are warm-up bound (most of their functions run a few
    hundred times, interpreted); an interpreted `__getattr__` hook at
    3.2x and `itemgetter` at 3.1x; and `__get__(self, *a)` at 7.6x
    compiled, which still makes the full call.
  - Batch 83 (2026-12-15) came from sweeps of stdlib calls, small
    whole programs and data-processing idioms. `pairwise()` and
    `batched()` over a range's cursor drain at once as over a list's;
    `enumerate()` over a `str`'s or range's cursor drains at once as
    over a list's (in `list()`, `tuple()` and `dict()`); a bulk `zip`
    takes range and `str` sources beside lists, tuples and tables; and
    `dict(zip(a, b))` over such sources takes its pairs from that bulk
    drain, where it stepped both sources a pair at a time.
    `list(map(list, zip(*rows)))` (the transpose) and `map(tuple, ...)`
    over an adapter whose items are always tuples drain at once, a
    `zip`'s rows made lists straight off its sources.
    `filter(str.isdigit, words)` and the other `str` predicates drain
    at once over exact strs, as `filter(None, xs)` does. A step of
    `enumerate(reversed(xs))` reads the item in place. A call site whose
    leaf builtin varies from call to call (`ops[name](a, b)` over
    `operator` functions) asks each callee's own kind, where it went
    through every lane and settled the site anew each call.
    Instructions, before, after (CPython 3.14): `list(pairwise(range(20)))`
    14,519, 8,086 (7,299); `list(enumerate(s, 1))` of eight characters
    8,048, 4,423 (3,822); `tuple(zip(xs, s))` of eight 11,525, 6,753
    (4,929); `list(map(list, zip(*m)))` of an eight-by-eight matrix
    23,423, 13,220 (12,016); `list(filter(str.isdigit, words))` of ten
    7,766, 4,943 (3,715); a comprehension over `enumerate(reversed(xs))`
    of 40 32,577, 26,960 (19,794); `dict(zip(d.values(), d.keys()))` of
    30 entries 27,067, 23,329 (17,134); 20 calls of `ops[name](acc, i)`
    18,872, 17,639 (15,266).
    Still slow: a recursive `lru_cache` function at 1.45x (spread over
    its lanes, about 1,540 instructions a call against 1,060),
    `string.Template.substitute()` at 1.4x (the `re.sub` callback's
    entry), `statistics.mean()` at 1.55x and a groupby over records at
    1.4x (flat profiles), and an exception caught in a callee whose
    handler can see it: each lazily running caller level then registers
    and returns uncleanly, about 1,560 instructions a level
    (`PurePosixPath(s).suffix` 1.27x, `contextlib.suppress` 1.55x).
  - Batch 82 (2026-12-15) came from an exception-idiom breakdown, a
    sweep of `functools.partial` call shapes and a 35-case sweep of
    class-heavy idioms. An `except E as name:` clause whose body never
    reads the name runs as a blind clause does, with no exception pushed
    or built, and the name is unbound after it as CPython's cleanup
    leaves it (an old value is released while handling, as the store
    releases it). A `functools.partial` over a Python class
    (`partial(Point, y=0)`) constructs its instance as a call of the
    class with the stored and given arguments merged, its `__init__` an
    activation of its own, where the partial's native `__call__` made
    the general call. Native callers of a pure leaf whose body is one
    of the tiny shapes (a field read, two fields compared: a class's
    `__lt__` under `sorted()`, its `__eq__` under `x in xs`) evaluate it
    without the two outer layers' per-call checks. A named tuple
    class's call at a compiled site (`P(1, 2)`) builds the tuple its
    generated `__new__` makes in place, where the site registered the
    caller's activation and went through the core loop's constructor.
    Instructions, before, after (CPython 3.14): `try: d[k] except
    KeyError as e: return None` 6,045, 1,530 (2,424); `raise E` caught
    by `except E as e` with the name unused 7,015, 2,789 (2,658); ten
    such misses in a loop 32,652, 14,797 (18,676); `partial(K, b=2)(1)`
    of a class with a Python `__init__` 9,703, 4,771 (2,832);
    `sorted()` of 20 slotted instances by `__lt__` 40,195, 38,858
    (36,608); `x in xs` of 20 instances by `__eq__` 8,922, 8,615
    (5,656); `P(1, 2)._asdict()` 6,957, 5,253 (5,821);
    `P(1, 2)._replace(x=3)` 6,823, 5,209 (7,984).
    Still slow: `x in xs` by a Python `__eq__` at 1.5x (the leaf call's
    layers, about 700 instructions an element against CPython's 550),
    `setattr(obj, name, v)` with a computed name at 1.4x (a flat
    profile), `set()` of instances with a Python `__hash__` at 1.25x, a
    `partial` over a class at 1.7x (the call registers its caller's
    activation), and the generator lifecycle: a one-yield generator made
    and finished costs 2,661 instructions against CPython's 1,358, about
    300 a step spread over 60 lines, and `await` of an object whose
    `__await__` is a generator 1.7x.
  - Batch 81 (2026-12-15) came from wall-time sweeps of sequence
    comparisons, a breakdown of the battery's threading case and a
    70-case idiom sweep. Comparing two tuples or lists item by item
    (`t1 == t2`, `xs < ys`, and the compiled pure-leaf comparison)
    settles a pair of machine ints first, where each pair went through
    the identity test and the general equality. `hasattr(x, name)` of a
    method that an instance's class supplies, under the default
    attribute access, is remembered for the class's version once a full
    read finds it, and answers without the miss test or a bound method
    made (`Condition.__init__` asks it three times of the lock it
    wraps). `list(d.items())`, `sorted()` of a list, a dict or a view,
    and the mapping-mixin and view drains copy their entries into a
    vector of the dict's length. `str.format_map(d)` and
    `template.format(**d)` render their fields in one pass that looks
    each value up once, where a check pass looked every field up first,
    and the call's operands leave the stack without a vector;
    `%`-formatting and `str.format` write an int's digits directly,
    where they went through Rust's general formatting machinery.
    Container slot methods called unbound (`list.__len__(x)`,
    `dict.__iter__(x)`) now refuse a receiver of another class, as
    CPython's slot wrappers do, and a format field cut short by the end
    of the string raises CPython's message for where it stopped.
    Container instructions, before, after (CPython 3.14): `T == T` of
    two 1,000-int tuples 28,728, 20,689 (69,272), and 3.89, 2.15
    nanoseconds of wall time an item (3.08); `L == list(L)` 52,220,
    42,408 (35,190); `hasattr(rlock, "_is_owned")` 3,150, 559 (903);
    `threading.Condition(lock)` 18,431, 11,283 (7,015);
    `list(d.items())` of 1,000 entries 189,491, 180,306 (217,388);
    `"{a}-{b}".format(**d)` 4,684, 3,668 (3,594); `"{a}-{b}".format_map
    (d)` 2,423, 1,667 (2,685); `"%s=%d" % ("k", 12345)` 1,318, 1,140
    (1,828); `"%(a)s-%(b)s" % d` 1,821, 1,477 (2,362).
    Still slow: `sys._getframe(1)` three calls deep at 4.2x (every
    pending caller registers a shell and then returns through the slow
    path, about 1,600 instructions an activation; `logging`'s
    `findCaller` pays it on every record), `except E as e` at 2.1-2.3x
    (the same registration), and the generator lifecycle at 2.0x,
    spread over a dozen steps.
  - Batch 80 (2026-12-15) came from a third wall-time sweep of bulk
    operations, over sorting, mapping, reducing and object building.
    `sorted()` and `list.sort()` with a key that yields exact ints or
    exact strs sort compact pairs of each key and its item's place (the
    place breaking ties, so the order is the stable one, reversed as
    CPython reverses) and then move the items to their places, where
    32-byte pairs of key and item moved through every merge.
    `sum(map(len, xs))` reads each length off the list's or tuple's
    cursor while the total is a machine int, and `list(map(itemgetter(i),
    rows))` reads each part off a row of tuples where it stands, without
    taking and releasing the row. `operator.add`'s native half
    concatenates two strs (`reduce(operator.add, strs)` made a full call
    each step). `list(product(xs, ys))` of two pools builds its pairs in
    two loops, each tuple copied whole. A builtin method bound to its
    receiver takes zero or two arguments as a pure callback, as it took
    one (`iter(xs.pop, None)`, `starmap(d.get, pairs)`).
    The loop tier appends an int, float or bool to a comprehension's list
    with room for it in line, as it appends one with `xs.append(v)`,
    where every item called the append helper, and calls a leaf builtin
    off its pin without counting a reference to it.
    Container instructions, before, after (CPython 3.14):
    `sorted(rows, key=itemgetter(0))` of 1,000 pairs 374,597, 312,708
    (369,346), and 17.2, 11.4 nanoseconds of wall time an item (12.3);
    `sum(map(len, strs))` of 1,000 strs 327,351, 29,323 (200,699);
    `list(map(itemgetter(1), rows))` of 1,000 pairs 208,713, 44,658
    (165,501); `reduce(operator.add, strs)` of 300 strs 419,112, 134,516
    (191,765); `list(product(xs, ys))` of 992 pairs 319,333, 262,957
    (222,319); `[x for x in xs]` of 1,000 ints in the loop tier 130,132,
    107,464 (about 120,000); `[x * 2.5 for x in fs]` 127.1, 105.4 an
    item (318.3).
  - Batch 79 (2026-12-15) came from wall-time sweeps of bulk operations
    over 1,000 items, which found operations that retire fewer
    instructions than CPython's yet run two to five times longer: an
    object cloned through an iterator moves through the stack in two
    halves, and reading it back whole stalls on store forwarding.
    `list(d.values())`, `list(d)`, `tuple(d.keys())`, `list(s)` and the
    like now copy each entry whole into a vector of the dict's or set's
    length, and `xs.extend()` and `xs += ` take a dict's, set's or dict
    view's entries the same way, in compiled code and in the method
    (where each went through a general iterator). A compiled
    `BUILD_TUPLE` or `BUILD_LIST` moves its stack slots in whole, into a
    pooled tuple when one is free, and a list's `+=` of another list
    copies it whole. `deque.extend()` and `extendleft()` of a list or
    tuple work on the deque's unguarded parts, and `extendleft` no longer
    keeps the placeholders it overwrites. A tuple's cached hash (CPython
    3.14 caches it too) answers `hash(t)` without first checking that
    its items hash without code, keys a compiled dict display, and
    probes a dict natively: a tuple key that is the stored key, or whose
    items pair up as equal ints and strings, is found without the
    general comparison (`k in d`, `d[k]`, `d.get(k)`). The loop tier
    calls a builtin the core loop's leaf lane runs (`isinstance`,
    `divmod`, `round`, `hash`) on arguments staged in place, where it
    built an activation shell per call. `list(starmap(f, rows))` over a
    list of lists or tuples evaluates a builtin callback row by row while
    it runs no code. `round(x, n)` with `n` from 1 to 22 scales `x` by
    `10**n` and, when the product lies clear of a halfway point by twice
    its rounding error, divides the nearest integer back, where every
    call formatted `x` exactly (often through bignum arithmetic) and
    parsed the digits. Latin-1 decoding writes UTF-8 eight ASCII bytes
    at a time and other bytes without a branch, where each byte was
    encoded as a `char`.
    Container instructions, before, after (CPython 3.14):
    `list(d.values())` of 1,000 ints 37,565, 24,500 (45,660), and 9.3,
    2.0 nanoseconds of wall time an item (3.7); `[].extend(d.values())`
    21.97, 1.72 nanoseconds an item (3.36); `hash(t)` of a 1,000-item
    tuple 17,464, 388 (745); `{t: 1}` 4,110, 767 (940); 100 `k in d` by
    tuple keys 65,176, 33,616 (30,077); 100 `d[k]` 53,976, 29,546
    (32,277); 100 `d.extendleft()` of an eight-item tuple 247,460,
    130,215 (98,633); 100 `xs.extend((i, i, i, i, i, i, i, i))` 136,500,
    94,513 (93,943); 100 `x += [i, i, i, i]` 106,830, 91,167 (83,956);
    `[isinstance(x, int) for x in xs]` of 1,000 1,811,237, 677,371
    (299,049); `[divmod(i, 7) for i in xs]` 2,810,688, 765,650
    (581,585); `[round(f, 1) for f in fs]` 4,662,399, 747,697
    (2,251,014); `list(starmap(add, rows))` of 1,000 two-item lists
    1,503,916, 540,750 (527,403); a Latin-1 decode of 500 bytes, half of
    them past ASCII, 10,578, 6,029 (2,357).
  - Batch 78 (2026-12-14) came from a 71-case idiom sweep, rechecked over
    10,000 to 20,000 iterations where a 2,000-iteration window had caught
    compile warm-up. `list(it)` and `tuple(it)` of a list's, tuple's or
    range's own iterator (`list(reversed(range(n)))`, `list(iter(xs))`)
    take the items left in place and run the iterator to its end, where
    the call published its caller's frame and drained the iterator
    through the general lane. `list(g)` of a `groupby` group over a
    string's iterator drains the group whole, as it did over a list's or
    tuple's. `list(combinations(pool, r))` builds its tuples in one loop,
    the result reserved, rather than through the iterator's step for each.
    `array.tolist()`, `list(a)` and `tuple(a)` read the commonest
    typecodes' items in loops of their own into a vector of the exact
    length, where each item went through the typecode's match and the
    vector grew. A `defaultdict`'s `default_factory` slot is keyed by a
    name interned once, where each construction interned it again.
    Instructions in the container, before, after (CPython 3.14):
    `list(reversed(range(10)))` 4,331, 3,438 (2,858);
    `[(k, len(list(g))) for k, g in groupby("aaabbc")]` 15,738, 12,562
    (8,563); `list(combinations(xs[:5], 2))` 7,513, 6,739 (5,740);
    `array("i", range(10)).tolist()` 2,055, 1,145 (1,297); three
    `defaultdict(list)[w].append(1)` 12,809, 12,282 (9,695).
  - Batch 77 (2026-12-14) came from a 55-case idiom sweep and a look at
    thread start, which cost four times CPython's instructions. A finished
    Python thread's OS thread now parks, up to eight of them, and the next
    `_thread.start_joinable_thread` or `start_new_thread` hands its job to
    a parked one, skipping the OS thread's creation and teardown (its
    stack, its thread-locals, the allocator's per-thread heap, the VM's
    per-thread records), which cost more than CPython's whole thread
    start. Every piece of per-thread Python state is reset between jobs
    (the context, `sys.monitoring`, trace and profile hooks, the running
    event loop, greenlets, `sys` settings, `tracemalloc`, `gc` and `ctypes`
    state, the type registry); a job that panicked or left a
    sub-interpreter entered ends its thread instead. The pool is off under
    free-threading, once an extension module has used the C API (whose
    `PyThreadState` and TSS values have no reset), in a `fork(2)` child
    (whose process ends when its last thread does), and under
    `WEAVEPY_THREAD_POOL=0`. A parked thread waits on `std`'s lock and
    condition rather than `parking_lot`'s, whose process-wide wait table a
    forked child inherits with the parked thread still queued, and
    `os.fork()`'s multi-threaded warning counts running threads only.
    Joining at exit waits for threads that threads started while it
    waited. Resetting `sys.monitoring` skips a table no tool touched, and a
    finished interpreter's direct-call records go to the next thread's
    interpreter instead of being freed and built again.
    `list(map(T, xs))` and `tuple(map(T, xs))` of a builtin type whose
    conversion of every remaining item runs no code (`list(map(int,
    s.split(",")))`) convert them all before taking any, then run the
    cursor to its end, where the call published its caller's frame and
    drained the map through the general lane. Compiled code calls a class
    with a native constructor (`OrderedDict()`, `itemgetter(1)`) through a
    type site the core loop now notes, and `OrderedDict(a=1, b=2)` takes a
    keyword constructor of its own. A property whose getter is an
    `lru_cache` wrapper is recognized at its attribute site once, so a
    site that also sees other classes checks it first. The weak
    reference miss filters, which only grew as a process weakly
    referenced objects that then died (every later death then took the
    precise path), are rebuilt from the live registrations at a
    collection once registrations since the last rebuild outnumber the
    live ones four to one.
    Instructions in the container, before, after (CPython 3.14): a raw
    `_thread.start_joinable_thread(f)` and its join 76,856, 24,056
    (11,071); `threading.Thread(target=f)` started and joined 206,579,
    136,664 (63,934); `list(map(int, "1,2,3,4,5".split(",")))` 7,782,
    4,944 (4,952); `OrderedDict(a=1, b=2)` 6,134, 4,154 (4,088);
    `IPv4Address.is_private` 4,165, 3,097 (2,685). Wall time in the
    container, in microseconds: the raw start and join 221, 101 (120);
    the `threading.Thread` one 361, 146 (157).
    Instructions retired on the Mac, before, after (CPython 3.14):
    `OrderedDict()` 2,186, 1,817 (1,544); `OrderedDict(a=1, b=2)` 6,629,
    4,027 (5,172); `itemgetter(1)` 2,115, 1,400 (1,591); an `A()` whose
    `__init__` stores `weakref.ref(self)` 5,476, 5,156 (2,849); a raw
    thread's start and join 215,786, 56,997 (103,129); a
    `threading.Thread`'s 372,405, 207,153 (183,871).
  - Batch 76 (2026-12-14) came from two idiom sweeps (55 and 95 cases)
    and the rest of batch 75's. Compiled code's subscript of a mapping
    proxy over an exact dict (`cls.__dict__[name]`,
    `MappingProxyType(d)[k]`) reads the dict, where it left compiled code
    every time, and a class's `__dict__` read at compiled code's site
    gives the proxy in place, where it took the interpreter's general
    read. A set display of instances whose class's `__hash__` (and, for
    two items with equal hashes, `__eq__`) evaluates as a warm pure leaf
    (`{a, b, a}`) is built in compiled code: the hashes are taken first,
    each item is kept unless it equals one kept before it, and the kept
    ones are inserted under their hashes, where `BUILD_SET` left compiled
    code. A hashed container's probe now calls the stored key's `__eq__`
    with the new key as its argument, as CPython does; it called the new
    key's. `functools.partial(f, *args, k=v)` of the exact class is built
    in place by its constructor hook, the keywords stored under the
    call's own name strings, where the keyword call went through the
    class's whole instantiation and built `String` pairs. A loop in a
    callee the frame JIT lowers in line with its caller (a function
    returning `{w: len(w) for w in ws}`) steps a list's, tuple's, range's
    or string's iterator in line, as the caller's own loops do, where
    every step called the inlined body's helper, and the body's `len(x)`
    of a plain container skips the general leaf call's lanes. A
    `functools.lru_cache` wrapper's native probe takes an argument that is
    an instance whose class's `__hash__` and `__eq__` evaluate as pure
    leaves (`ipaddress` keys its cached properties on the address), and
    settles a hit in a bounded cache that has left native mode too,
    moving the entry to the end under the hash it was found by, where
    each hit ran the wrapper's Python-visible fallback. A property whose
    getter is such a wrapper (`ip.is_private`) reads the cached value at
    compiled code's site. `operator.attrgetter("name")` and
    `attrgetter("value")` of an enum member read the field as the member's
    own `.name` does, where they called `enum.property.__get__`. A pure
    leaf's method load off an unboxed float (`x.as_integer_ratio()` in
    `statistics`' `_exact_ratio`, `x.is_integer()`) takes the float type's
    method, as one off an int did; it declined, and a callback that made
    one ran as a full activation for every item.
    Instructions in the container, before, after (CPython 3.14):
    `MappingProxyType(d)[1]` 4,327, 951 (1,373); `C.__dict__["a"]` 1,218,
    621 (831); `"a" in C.__dict__` 1,242, 645 (804);
    `C.__dict__.get("zz")` 2,219, 1,622 (1,295); `{a1, a2, a1}` of
    instances with Python `__hash__` and `__eq__` 5,244, 3,033 (2,826);
    `{A(1), A(2), A(1)}` 9,563, 7,086 (6,408); `partial(int, base=2)`
    5,338, 2,357 (1,633); `partial(int, base=2)("101")` 7,257, 4,270
    (4,131); `mk(words)` returning `{w: len(w) for w in ws}` over nine
    words 6,809, 5,997 (5,127); an `lru_cache` hit keyed on an instance
    with a Python `__hash__` 5,324, 2,859 (2,539);
    `IPv4Address.is_private` 10,350, 4,165 (2,685);
    `attrgetter("name")(Color.RED)` 5,680, 1,799 (1,675);
    `statistics.mean` of 50 integral floats 248,751, 192,197 (136,687);
    `list(map(f, xs))` over 50 floats with `f` returning
    `x.is_integer()` 62,534, 48,980 (33,340).
  - Batch 75 (2026-12-14) came from two idiom sweeps (62 and 86 cases)
    and from breaking down the battery's `context_managers_generators`
    case. A closure's `callback(*args, **kwds)` over keywords it captured
    (`contextlib.ExitStack`'s `_exit_wrapper`) now passes no keywords when
    the captured mapping is empty and a copy of it otherwise, then runs
    the `CALL_FUNCTION_EX` as its helper does, where the merge made, filled
    and released a dictionary each call. `getattr(x, name, default)` and
    `hasattr(x, name)` of a named tuple, or of a list, dict or str
    subclass's instance, settle a name that isn't a field or an attribute
    in place: the instance's own dictionary holds no such key and the
    payload type has no such attribute, so the default comes back without
    the miss's error. `setattr(obj, "v", x)` of a plain instance whose
    class's `v` is a property with a Python setter that is a warm effect
    leaf (`self._v = x`) evaluates the setter in place, as a compiled
    `obj.v = x` runs it. Two exact lists or tuples of instances whose
    `__eq__` is a warm pure leaf compare item by item in place, from
    compiled code's comparison site and from the protocol's first step,
    where each item went through the protocol's layers. A call of a
    class whose metaclass defines `__call__` as a Python function (a
    singleton or registry metaclass) binds the class as that function's
    receiver at compiled code's call site, as the core loop binds it,
    and takes the direct call; the metaclass's `super().__call__(*args,
    **kwargs)`, or `type.__call__(cls, *args, **kwargs)`, with no keywords
    builds the instance as a call of a class whose metaclass calls like
    `type` builds it, where the slot wrapper's general call ran the
    instance's `__init__` in the core loop. The metaclass's `__call__` is
    looked up once per metaclass version (the function held weakly), and
    `enum`'s own `EnumType.__call__` stays on the native `SomeEnum(value)`
    lane. A class's read of a native method that `type` defines
    (`type.__call__`, `C.__init__`, `object.__repr__`) is memoized at
    compiled code's site, since it's no data descriptor and the class's own
    entry wins; it went through the interpreter's general read, the
    caller's frame registered first. A store-only `__init__` may now
    store a parameter or, when it is `None`, a fresh empty list or dict
    (`self.tags = [] if tags is None else tags`, or `tags if tags is not
    None else {}`), mid-body or as its last statement, whose tail the
    compiler emits twice (either `STORE_ATTR`'s site then proves the
    store's position), so the instance is built without running the
    `__init__`, where it ran in the leaf-plan interpreter. Each compiled
    `FOR_ITER` also stepped a range's, a list's and a
    tuple's iterator in line whatever its site had seen, because the core
    loop left those loops' sites unsettled: a site now settles at a list's
    or tuple's first step and at the `GET_ITER` that makes a range's
    iterator, a settled site steps only its kind in line (any other through
    the helper), and a loop whose body the compile leaves to the core loop,
    never having run it, steps through the helper alone. The loops of
    `fnmatch.filter` and `glob` lowered to 287 IR instructions each and
    lower to 124 now; the battery's `glob_fnmatch` case compiles 3,296 IR
    instructions where it compiled 4,021, and runs 50.2 million
    instructions past an empty run's where it ran 51.9 million.
    Instructions in the container, before, after (CPython 3.14): `w(None,
    None, None)` of an
    `_exit_wrapper` closure 1,848, 1,172 (1,182); `w(*d)` of it 2,432,
    1,757 (1,311); `getattr(nt, "missing", None)` of a named tuple 2,799,
    843 (567); `hasattr(nt, "missing")` 1,976, 942 (518);
    `getattr(xs, "missing", None)` of a list subclass's instance 1,068,
    829 (621); `setattr(obj, "v", 2)` through a property 2,701, 1,688
    (1,071); `[a, b] == [c, d]` of instances with a pure-leaf `__eq__`
    5,568, 1,992 (1,629); a call of a class whose metaclass's `__call__`
    returns `super().__call__(*a, **k)` 6,305, 4,072 (3,497); one that
    returns `type.__call__(cls, *a, **k)` 13,757, 4,423 (4,030);
    `P(i, 2)` of a class whose `__init__` ends `self.tags = [] if tags is
    None else tags` 3,061, 2,119 (1,627); one storing `[] if tags is None
    else tags` and `index if index is not None else {}` mid-body 3,573,
    2,481 (1,829). What's
    left: `Node(1, Node(2))` of a slotted class is 1.46 times CPython
    where one construction is 1.1, because tier 2 claims the loop and
    its Python-constructor call costs about 400 instructions more than
    the frame JIT's in-line one; a set display of instances with a Python
    `__hash__` is 1.7 times CPython and `list(obj)` through a Python
    `__iter__` 1.8, both spread over 20 to 40 functions; an `__init__`
    that computes anything else (`tags or []`) still runs in the
    leaf-plan interpreter, about 95 instructions an operation (native
    code, which buffers its stores, is slower still); creating a
    generator costs 1,675 instructions against
    CPython's 826 and a `groupby` step 1,960 against 965, spread over the
    pooled frame's set-up and the iterator protocol.
  - Batch 74 (2026-12-14) came from the rest of the batch 72 sweep and
    from breaking down the battery's `context_managers_generators` case. A
    `functools.partial` that stores keywords for a native function or a
    bound native method with a registered keyword half (`partial(round,
    ndigits=2)`, `partial(sorted, key=len)`, `partial(max, default=0)`,
    `partial(s.split, sep=",")`) binds them to the function's parameters
    by name and runs the half where the arguments are, in compiled code
    and in the core loop. Before, the partial's native `__call__` built a
    `String` pair per keyword and made the general call. A type's method
    called with keywords through the type (`str.split(s, sep=",")`,
    `int.to_bytes(n, length=2, byteorder="big")`, `list.sort(xs,
    reverse=True)`) now takes its method's keyword half too, the receiver
    being its first positional; the half declines a receiver of the wrong
    kind, which the type's shim then rejects as before (`bytes` and
    `bytearray` keep their shims, whose halves take either kind). A
    forwarding wrapper's `fn(*args, **kwargs)` with no keywords evaluates
    a warm leaf target in place, as `fn(*args)` already did. A function
    whose code has cell variables of its own (one that defines a closure
    over its parameters or locals) now takes compiled code's in-line
    direct entry, which makes its cells fresh, where it went through the
    general direct call. Instructions in the container, before, after
    (CPython 3.14): `partial(round, ndigits=2)(x)` 7,472, 2,464 (3,665);
    `partial(sorted, key=len)(words)` 7,115, 3,170 (3,311);
    `partial(max, default=0)([])` 6,032, 1,549 (2,480);
    `partial(str.split, sep=",")(s)` 6,688, 2,061 (2,334);
    `str.split(s, sep=",")` 3,115, 1,908 (1,389); a `*args, **kwargs`
    wrapper over a leaf 2,258, 1,868 (1,746); a call of a function that
    makes a closure and drops it 2,552, 2,363 (1,618); an empty
    `contextlib.ExitStack` block 7,535, 7,241 (5,193). What's left:
    making a closure still costs about 1,300 instructions over a
    cell-free function's call where CPython's costs 520, spread over the
    cells' and closure tuple's allocations and releases with no single
    step to cut; `dict(zip("abc", gen(3)))` is 1.6 times CPython, spread
    over the zip and generator steps; `except E as e` and a clause whose
    body makes a call still register the raising frame (2 to 3 times
    CPython per catch), but the battery takes only about 12,800 such
    catches, roughly 15M instructions, so the lazy traceback entries
    that would avoid it are put off.
  - Batch 73 (2026-12-14) came from breaking down the everyday battery's
    `inspect_typing_ops` case. `isinstance(obj, spec)` and
    `issubclass(cls, spec)` in compiled code now call a Python
    `__instancecheck__` or `__subclasscheck__` directly, as `len(obj)`
    already calls a Python `__len__`, when `spec` is a class-like instance
    whose class defines the hook (the `typing` aliases: `typing.Hashable`,
    `typing.List`) or a class whose metaclass does (a runtime-checkable
    `typing.Protocol`, or any user metaclass except `abc.ABCMeta`, whose
    native check already ran in place). A warm hook whose body is a pure
    leaf is evaluated in place. Before, the call's fast half declined, so
    the general lane ran it, and the caller's frame was registered first
    and its return left compiled code. The hook's answer is now taken by
    its truth as CPython's `PyObject_IsTrue` takes it, a `__bool__`
    included, where the general path had read an instance as true.
    Instructions in the container, before, after (CPython 3.14):
    `isinstance(3, c)` with a hook that returns `True` 2,796, 1,009
    (1,299); `isinstance(3, typing.Hashable)` 6,857, 4,676 (4,458);
    `issubclass(int, e)` with a Python hook 2,224, 1,690 (1,602);
    `isinstance(3, K)` of a class whose metaclass's hook returns `True`
    3,664, 1,559 (1,299); `isinstance(h, P)` of a runtime-checkable
    protocol that `h` satisfies 7,575, 5,045 (3,440). What's left: a
    protocol check that misses runs `inspect.getattr_static` and catches
    its `AttributeError` (1.8 times CPython); `typing.List[int]` and
    `G[int]` are 1.4 to 1.5 times, spread over the `_tp_cache` wrapper's
    `*args, **kwds` call; a raise caught by a clause whose body makes a
    call (`except KeyError: return mo.group()` in
    `Template.safe_substitute`) still registers the raising frame and its
    caller, 2.2 times CPython.
  - Batch 72 (2026-12-13) came from an 88-case sweep of standard-library
    idioms (`abc`, `contextlib`, `hmac`, `itertools`, `array`, `struct`,
    `collections` and the like) and from `pathlib`'s `relative_to`. A
    generator suspended at a `yield` inside `try: ... except SomeError:`
    now finishes quietly when it's closed or dropped, as one suspended
    outside any handler already did, when every clause a `GeneratorExit`
    would pass through names (by global) exception classes none of which
    is `GeneratorExit` or a base of it; clauses that can catch it,
    `finally` and `with` blocks, and names that don't resolve still run as
    a thrown `GeneratorExit` runs them. This was the end of every
    `Sequence.__iter__` that a `for` broke out of or an `in` test answered
    early, which threw the exit, unwound the frame and queued its
    finalizer. A `__getitem__` that raises into a caller's clause that
    can't observe the exception (`Sequence.__iter__`'s `except
    IndexError: return`) is swallowed there as a call's raise already was,
    without registering the callee's frame. `hashlib.new` and `_hmac.new`
    run in place from compiled code, where `hmac.new(key, msg, "sha256")`
    left it twice a call. `list(chain(xs, ys))` and
    `list(chain.from_iterable(rows))` over lists, tuples, strings and small
    ranges collect at once when the drain can't stop partway and its end
    releases nothing that runs code, as do `list()` and `tuple()` of a
    `struct.iter_unpack` iterator, an `array` and a `deque`, so the caller
    no longer publishes its frame for the general lane. `sum()` of an
    array of floats adds off its buffer with CPython's compensated float
    loop. Instructions in the container, before, after (CPython 3.14):
    closing a generator suspended in `try: ... except IndexError:` 13,996,
    2,766 (3,886); `0 in seq` of a three-item `Sequence` subclass whose
    `__getitem__` raises `IndexError` 17,525, 4,045 (5,108); `5 in seq` of
    it 16,290, 10,458 (7,030); `hmac.new(b"k", b"msg",
    "sha256").hexdigest()` 57,344, 41,207 (24,116); `list(chain(xs, xs))`
    5,023, 4,201 (2,978); `list(chain.from_iterable(mat))` 4,915, 3,884
    (3,116); `sum(array("d", [1.0, 2.0, 3.0]))` 3,008, 1,795 (1,720);
    `PurePath.relative_to` 186,580, 172,473 (127,722). What's left: `hmac`
    still runs the pure-Python HMAC (a native `_hmac` would also switch on
    CPython's builtin-HMAC tests for sha3 and blake2); a raise caught by
    `except E as e` whose exception escapes materializes two frame objects
    for its traceback (3.6 times CPython); `contextlib.suppress` publishes
    its frame for the traceback `__exit__` receives (1.8 times);
    `functools.partial(round, ndigits=2)(x)` is 3 times (a stored keyword
    over a builtin without a keyword leaf half).
  - Batch 71 (2026-12-13) came from an 81-case sweep of everyday idioms
    (dataclasses, enum flags, `json`, `pathlib`, `textwrap`, `bisect`,
    `itertools`, `random`, `datetime` and the like). A property getter of
    the form `try: return self._x` (pathlib's cached properties) is now
    the field-getter shape, read at its field's place without evaluating
    the body; a slot read whose field shortcut was never filled fills it
    from the site's polymorphic entry; and a frameless evaluation reads a
    property through the getter its site remembers before trying the
    class-value and field lookups that miss for it. Keyword calls of the
    `bisect` functions (`lo=`, `hi=`, and `key=len` or another builtin with
    a leaf half) settle in place, where they published the caller's frame
    for the keyword lane. `list(zip(..., strict=True))` takes every row at
    once when the sources have as many items left. A `groupby` group under
    a builtin key drains whole with the key's kind resolved once. A fix: a
    frameless evaluation that built a list from an iterator it was handed
    (`lambda: list(z)` for a `zip` the caller holds) could step it and then
    decline, so the ordinary call found it empty for 64 calls; such
    constructions now decline before stepping anything. Instructions in
    the container, before, after (CPython 3.14): `p == q` of two
    `PurePosixPath`s 4,031, 2,993 (1,790); `bisect_left(xs, 4, lo=1)`
    2,562, 1,232 (1,594); `bisect_left(words, 4, key=len)` 3,825, 1,665
    (1,979); `list(zip(a, b, strict=True))` of five-item slices 8,941,
    6,200 (6,042); `list(g)` of each group of `groupby(words, key=len)`
    16,470, 14,505 (8,491). What's left: `groupby` is still 1.7 times
    CPython; an `enum.Flag` iteration is 1.6 times (a generator over
    `_iter_bits_lsb`); `pathlib`'s `relative_to` and `parents` are about
    1.5 times, spread over many small steps; `string.Template.substitute`
    is 1.3 times.
  - Batch 70 (2026-12-12) came from splitting `configparser`'s
    `read_string` (1.45 times CPython's instructions) into pieces. A
    compiled `for x in map(f, xs)` over a list or tuple whose callback is
    a Python function or bound method that runs code (it calls or stores,
    so no step that runs no code takes it) now takes the next item and
    calls `f` directly from the loop's own site, as a `CALL` there would,
    where each item went through the adapter's general step and a lean
    activation of its own. A `StopIteration` the callback raises still ends
    the loop, as CPython's `map` exhaustion does, including after the call
    switched to the interpreter (a new `ForIter` call operator settles it
    there). Regular expression `match`, `search` and `fullmatch` take a str
    subclass's instance natively (`configparser`'s `_Line`), reading its
    payload as `_sre` reads any str's buffer, where they fell back to the
    Python bodies; group slices of it are exact strs, as CPython's are. The
    matcher works out once per pattern whether each repeat's body has a
    capturing group, instead of at each repeat's start, and a greedy repeat
    whose body is one character test after lookaheads with quick bodies
    (`(?:(?!=|:)\S)*`) steps a character at a time in place. Instructions
    in the container, before, after (CPython 3.14): `p.search(s)` of a str
    subclass 9,326, 2,028 (1,942); `p.match(s)` 9,509, 2,208 (2,069); the
    cost of `for v in map(spec.wrap, lines)` over calling `spec.wrap`
    directly 2,384, 1,090 an item (426); configparser's option regex match
    7,673, 6,722 (5,267); `read_string` of 40 sections 8.75 million, 7.49
    million (6.02 million). What's left there is diffuse: its line loop is
    `enumerate(map(...))` over a `StringIO`, which the new lane doesn't
    take, and str subclass construction is about twice CPython's.
  - Batch 69 (2026-12-12) came from a second idiom sweep. A compiled
    comparison whose method `functools.total_ordering` derived (`a >= b`
    of a class defining `__lt__`, and the other eleven) evaluates the
    class's root method's pure leaf in place and combines its answer
    with `self == other` or `self != other` as the derived method does,
    where the derived method's own evaluation nested a call of the root
    through `type(self).__lt__`. A root that answers `NotImplemented` or
    anything but a bool, an equality method that isn't a pure leaf, and
    any hook take the method as before. (The native comparisons, as
    `max(xs)` makes, keep evaluating the derived method's plan whole:
    two evaluations cost them 7% more.) Instructions in the container,
    before, after (CPython 3.14): `a >= b` 1,783, 937 (1,432); `a > c`
    of equal values 2,695, 1,680 (2,734); `a <= c` 2,454, 1,501 (2,129);
    `x < y` over `__gt__` 2,708, 1,734 (2,738). What's left from the
    sweep: `statistics.mean` at 1.62, whose `for n, d in
    map(_exact_ratio, values)` loop calls its Python callback through
    the native adapter's lean activation (about 600 instructions of
    entry a call); `isinstance(x, typing.Hashable)` at 1.41, through the
    same entry for `__instancecheck__`; `inspect.signature` at 1.29,
    mostly keyword binding for its `Parameter` calls; and argparse's
    `parse_args` at 1.42 once warm, whose nested `take_action` tier 2
    rejects and the frame JIT waits `CALL_WAITS` triggers to take.
  - Batch 68 (2026-12-12) came from an idiom sweep and the
    class-protocol sweep. `itertools.accumulate` over a range sums it
    natively, and `dict(zip(keys, range(n)))` takes the pure pair
    constructor with a range on either side. `str()` of a plain
    `Decimal` (a short coefficient and no exponent form) is written
    straight into a stack buffer. A lambda that returns a tuple of two
    to four of its argument's attributes, subscripts or keys
    (`lambda p: (p.y, p.x)`) is recognized as a part shape, so sort,
    `min` and `max` keys build each key natively. A compiled `for` loop
    over `chain(xs, ys)` moves to the next list or tuple source in the
    spent cursor's own cell, and over `zip(xs, ys)` of two list or
    tuple cursors takes the pair step ahead of the adapters' general
    lanes. Both adapters end the loop in place when releasing their
    short sources frees nothing that could run code: each item's count
    is checked against its places in all the sequences that die
    together, where the old test accepted only scalars, so slices of
    instances took the general end. Instructions in the container,
    before, after (CPython 3.14): `list(accumulate(range(6)))` 6,246,
    3,547 (3,151); `dict(zip(ks, range(4)))` 5,873, 4,183 (3,719);
    `str(Decimal("1.5"))` 1,182, 918 (855);
    `sorted(pts, key=lambda p: (p.y, p.x))` of eight points 12,886,
    8,010 (8,952); `for _ in chain(ql[:3], ql[:3])` of instances 8,076,
    6,109 (3,307); `for _ in zip(ql[:5], ql[:5])` 8,068, 6,840 (4,023).
    What's left: a metaclass `__call__` that calls
    `super().__call__(*a)` at 1.95, spread over seven layers;
    `Template.safe_substitute` at 1.53, mostly its callback frame and a
    caught `KeyError`; and the order in which a `chain` or `zip`
    releases its sources' items at a loop's end, which differs from
    CPython's (CPython releases the sources last first).
  - Batch 67 (2026-12-12) came from `csv`, `enum`, `weakref`,
    `functools` and `inspect` sweeps. `csv.reader(f, "excel")` and
    `csv.DictReader` read a registered dialect's settings from a cache
    kept for the dialect instance, where each reader rebuilt them from
    its attributes. A class's lack of `__next__`, `__len__` and
    `__length_hint__` is remembered for its version, so `list(obj)` and
    `iter()`'s result check skip the lookups. Two members of an
    `IntEnum`, or one and an `int`, compare as their payloads when the
    class inherits `int`'s comparisons. A `mappingproxy`'s methods keep
    a memo tag, so compiled code reuses its method lookups. A weak
    reference keeps its hash where `hash(wr)`, dict and tuple keys, and
    `lru_cache` keys read it in place, and `weakref.ref(obj)` finds a
    cached reference before checking the class's weak-reference
    support. An `lru_cache` call spread from a tuple or list
    (`f(*args)`, as `typing` calls its caches) takes the cache's hit
    path in compiled code. A class attribute holding a class whose
    metaclass is `type` (`_member_type_ = int`) is stamped at its site
    as a value no access binds, and compiled code reads such values,
    and strings and other objects of that kind, in line through a local
    or a stack receiver. A site whose class-entry stamp an earlier class
    took gives it up after seven refused fills, where `Flag._get_value`'s
    site, claimed by an enum built at import, missed for every later
    class. Fix: `list(obj)` of an object whose `__len__` returns a
    negative number now raises `ValueError`, and a bad
    `__length_hint__` result raises as CPython's does. Instructions in
    the container, before, after (CPython 3.14): `csv.DictReader(f)`
    10,145, 6,646; `list(csv.DictReader(io.StringIO(t)))` of three lines
    42,760, 38,227; `list(It())` of a three-item iterator class 10,200,
    9,137; `E.A == E.B` of an `IntEnum` 485, 244 (379);
    `kind < VAR_POSITIONAL` of `inspect._ParameterKind` members 723, 307
    (358); `sig.bind(1)` 31,858, 29,270 (17,225); `hash(wr)` 1,695, 379
    (444); an `lru_cache` call with two weak-reference arguments 4,750,
    1,303 (1,081); `f(*args)` of an `lru_cache` function 6,155, 969
    (994); `inspect.getattr_static(cls, "x")` 21,610, 11,534 (7,863);
    `IP.R | 2` of an `IntFlag` 18,347, 10,359 (9,690); `self.kind` with
    `kind = int` on the class 2,255, 392 (503); `o.kind` of a class's
    string in a loop 283, 135 (224), through a global 391, 186 (255).
    What's left: `od.values()` of an `OrderedDict` at 2.3 (the view is
    a Python-level instance); `weakref.ref(obj)` creation at 2, which
    allocates several objects; `ipaddress`'s `a in net` at 1.66; and
    `datetime.date` subtraction at 1.51. A class attribute holding a
    class whose metaclass defines `__get__` still isn't bound when read
    (a gap every release has had).
  - Batch 66 (2026-12-12) came from object-protocol and stdlib sweeps.
    A method-style load of `__class__` (`self.__class__(value)`, as
    `enum.Flag`'s operators and many `__add__` methods build their
    result) missed every compiled method cache and resolved the name
    through the class's full lookup; where `object`'s descriptor answers
    it, it's now the instance's class with an empty self slot.
    Compiled `GET_ITER` builds the sequence iterator for a class the
    interpreter remembers as iterated through `__getitem__` alone. A
    one-character ASCII case mapping (`c.upper()`) returns the shared
    one-character string. A compiled read of a native iterator's
    `__next__` as a value (`next = it.__next__`, as `heapq.merge` reads
    it) takes the builtin method lane the containers take. heapq orders
    two exact lists (`heapq.merge`'s `[value, order, next]` entries) by
    their native items in place. In a compiled pure leaf, `s.isdigit()`
    and the other ASCII predicates of an exact `str` (`isalpha`,
    `isspace`, `isascii`, `isalnum`, `isdecimal`, `isnumeric`,
    `islower`, `isupper`) are answered over its bytes, past the method
    slot and kind lookups. `binascii.b2a_base64(data, newline=False)`
    and `a2b_base64(data, strict_mode=b)` read a `bool` flag in place
    and encode or decode the bytes where they lie, where each call
    built a keyword list with a fresh `String` and copied its input.
    Instructions in the container, before, after (CPython 3.14):
    `(Perm.R | Perm.W) & Perm.W` of an `enum.Flag` 13,924, 11,370
    (12,254); `obj.same()` returning `self.__class__(self.x)` 3,011,
    1,796 (1,474); `for x in seq` over a `__getitem__` class 9,370,
    7,950 (6,329); `list(map(methodcaller("upper"), chars))` 5,320,
    4,871 (3,478); `list(heapq.merge(a, b))` of three items each 36,002,
    32,931 (18,529); `ipaddress.ip_address("192.168.1.1")` 20,417,
    19,028 (16,617); `base64.b64encode(b"hello world!")` 1,962, 1,711
    (1,725). What's left: `heapq.merge` at 1.78, spread over its
    generator's steps and its `heapreplace` loop; the
    compiled leaf call's plumbing (about 240 instructions a callback
    call into a plan, 140 a builtin call inside one); and
    `PurePosixPath / "x"` at 1.14, where the constructor's direct call
    costs about 670 instructions spread over the frame set-up.
  - Batch 65 (2026-12-12) came from keyword-call, class-idiom and
    small-program sweeps. A keyword call at a site with a body compiled
    in line (`unquote(s, encoding=e, errors=r)`) fell back to the
    general keyword call whenever the in-line body's guards declined;
    it now takes the site's in-line keyword entry first, as a site
    without such a body does. `types.MappingProxyType(d)` of an exact
    dict is a pure constructor call, and an enum class's `__members__`,
    read with `EnumType`'s own property, is the view of its member map
    built in compiled code with no call. The tables an enum's iteration
    reads (`_member_map_` and `_member_names_`, and whether
    `__members__` is the stock property) are remembered for the class's
    and metaclass's versions, where each `for m in Color` looked them up
    three times. Compiled `GET_ITER` takes a proxy over a dict as it
    takes the dict. A compiled store through a Python `__set__`, a
    property's setter or a class's `__setattr__` remembers the function
    for the site, the class's version and a descriptor's class's
    version, held weakly. A set's in-place mutation looks for deferred
    operations only when some are queued. A `functools.lru_cache` miss
    of a function whose compiled leaf evaluation has given up (a
    recursion whose inner calls miss) runs it framed at once, where
    each miss first ran the leaf checks. A dictionary probe by a tuple
    of `int`s and `str`s hashes it in one pass, and tuple keys compare
    the same string object without reading it. Fixes: `dict(proxy)` of
    a proxy over another mapping or proxy read the proxy as an iterable
    of pairs (CPython reads its keys and items). Instructions in the
    container, before, after (CPython 3.14): `unquote("ab",
    encoding=e, errors=r)` 2,339, 1,743 (1,695); `parse_qs(q)` 36,455,
    32,991 (27,810); `MappingProxyType(d)` 2,691, 403 (887);
    `Color.__members__["G"]` 6,603, 950 (1,645); `for k in
    Color.__members__` 8,254, 1,464 (2,051);
    `list(Color.__members__.items())` 8,535, 2,885 (3,157); `for c in
    Color` of three 5,528, 4,727 (4,216); `u.d = 5` through a Python
    `__set__` 2,927, 2,451 (1,321); two `s.add(H(1))` of a class with
    `__hash__` and `__eq__` 9,574, 9,188 (5,278); `fibc(15)` of an
    `lru_cache` function after `cache_clear()` 52,082, 48,274 (31,128);
    five `trans[(state, event)]` lookups 5,056, 4,520 (3,882). What's
    left: the `__set__` store at 1.86, spread over the plain store's
    descriptor check, the direct call and the `setattr` inside;
    `lru_cache` recursion at 1.55 (a miss's probe, store and framed
    call); a metaclass `__call__` forwarding `super().__call__(*a,
    **k)` at 1.79; `itertools.pairwise` loops at 1.57; and
    `d.setdefault(k, []).append(v)` at 1.47, where each new list's
    deferred collector entry costs about 74 instructions.
  - Batch 64 (2026-12-12) came from stdlib sweeps (`inspect`,
    `weakref`, `operator`, `collections`). A `mappingproxy`'s method
    load (`sig.parameters.values()`) takes its type's native method in
    compiled code, where every call left it; over an instance mapping
    whose class answers the name with a native method (an
    `OrderedDict`'s) and doesn't shadow it, the proxy calls that body
    with the mapping first, with no bound method built and no general
    call. `list.extend` of a tuple's or list's iterator
    (`values.extend(arg_vals)` in `Signature.bind`) copies the cursor's remaining
    items in one borrow, in compiled code and in pure leaves, where the
    call left compiled code. Two members of one `IntEnum` or `StrEnum`
    compare as their values with the class's inherited equality checked
    once. An `OrderedDict`'s forward key, value and item iterators take
    the pure step the adapters (`chain`, `zip`, `map`, `enumerate`) use
    when the next key is a `str` or `int` the dict finds natively. A
    `WeakKeyDictionary` store and membership test, and a `WeakSet`
    membership test, call the tables' native fast halves in compiled
    code: the store lane took only `str` and `int` keys and refused a
    method with a keyword body beside it, and membership had no lane for
    a native `__contains__`. `operator.attrgetter(*names)` over a named
    tuple remembers each name's field position for the class's version,
    where each call looked every name up. Fix: an `OrderedDict`
    iterator checked the order's size where CPython checks the dict's,
    so a `dict.__delitem__(od, k)` after the iterator's creation went
    unnoticed (CPython raises `RuntimeError`); the iterator now records
    and checks the dict's size. Instructions in the container, before,
    after (CPython 3.14): `sig.bind(1, 2, 3, d=4)` 39,765, 31,762
    (18,263); `mappingproxy(od).values()` 5,763, 3,071 (787);
    `v.extend(iter(t))` 3,738, 1,700 (1,664); `k == K.B` of an
    `IntEnum` 774, 690 (530); `for v in chain((), it)` over a partly
    consumed `OrderedDict` values iterator 14,192, 11,392 (4,157);
    `wkd[obj] = 1` 4,327, 1,719 (2,230); `obj in wkd` 3,874, 1,793
    (2,071); `attrgetter("a", "b")(nt)` 1,635, 992 (892);
    `attrgetter("c")(nt)` 930, 563 (561); `sorted(nts,
    key=attrgetter("a", "b"))` of ten 19,238, 13,725 (11,616). What's
    left: `sig.bind` at 1.74, spread over the keyword-call binding of
    `_bind(args, kwargs)` (about 700 instructions a call in
    `kw_names_fill_locals` and `direct_call_kw`), the `OrderedDict`
    view and iterator construction, and `Parameter` reads; the
    `mappingproxy(od).values()` call itself at 3.9 (the proxy's general
    method call and the view instance's construction, about 500 of
    each); `urllib.parse.parse_qs` at 1.31 (seven keyword calls a
    parse); `contextlib.ExitStack` at 1.45 (its `__exit__` makes a
    closure each call, as CPython's does, at twice the cost);
    `statistics.mean` at 1.40 (`Fraction` arithmetic spread over its
    Python methods); and `io.BytesIO` construction and reads at 1.69,
    spread over construction, copies and two native reads.
  - The bench gate's macOS leg reads `attr_access` 14% to 20% over the
    merge base run after run (and `str_methods` 11% to 22%), at the 15%
    limit, while on x86 both builds execute the same instruction counts
    and time the same. For the next run that flags a fixture, the gate
    job now prints each flagged fixture under five tier settings for
    both binaries, with instructions and cycles on macOS
    (`tools/bench_gate_counts.py`): equal counts with unequal times are
    the runner or the layout, unequal counts name the tier.
  - Looked at and left: the frame JIT waits 128 call heats before taking
    code whose call entry tier 2 missed and whose loops haven't run
    (`argparse`'s `take_action` and `_format_action`, the case's hottest
    functions, are still interpreted after 2,500 iterations). Taking
    them at the first heat changes the case by under 1.5%: their bodies
    are calls and attribute reads that cost about the same compiled.
  - Why wall time trails instruction counts on the battery's worst
    cases, from a cache and branch simulation of `argparse` in steady
    state (cachegrind, iterations 1,500 to 2,500): an iteration takes
    99,500 first-level instruction-cache misses to CPython's 28,600,
    38,600 data misses to 16,700 and 47,500 mispredicted branches to
    31,900, on 1.91M instructions to 1.27M. At 12 cycles an instruction
    miss, 8 a data miss and 18 a misprediction that models the measured
    cycles of both (3.2M and 1.5M an iteration): the instruction misses
    are 40% of WeavePy's time and most of its distance from CPython. They
    are spread over 1,400 functions, the largest (compiled code) 11%, at
    about one miss every 19 instructions, which is every cache line the
    program fetches: the working set of an iteration is far beyond the
    32 KB cache, so what counts is how many instructions run, not which.
    Compiling the runtime with a quarter of the inlining (LLVM's
    threshold at 60) changed nothing (2.9% more instructions, 0.9% more
    misses).
  - Looked at and left: thread start-up (a started and joined thread
    costs about 470,000 instructions to CPython's 150,000; the main thread
    waits on the GIL hand-off and the kernel's thread teardown, and a
    smaller worker stack reserve changed nothing), the rest of
    `threading.Thread()` (`_ThreadHandle()` 6,800 against 1,400, `Event()`
    12,200 against 7,800), and `Enum` class creation (2.2 times CPython's
    instructions, spread over `enum.py`'s Python code).
  - What's left. Battery geomean 1.178 instructions and 1.052 cycles
    (from 1.197 and about 1.08 at the day's start). The worst cases are
    flat profiles of interpreted library code: argparse's per-iteration
    cost is 2.3 times CPython's with both JITs off or on, since it runs
    mostly cold code, where the core loop's call and return cost about
    700 instructions to CPython's 200. Exceptions (a raise caught in the
    caller 2.1, same frame 1.7) spread over about 40 helpers, creating the
    instance alone about 680 instructions to 250; a generator resume's
    trampoline is 291 instructions of checks and setup, `FOR_ITER`'s
    dispatch to it 80 more.

- **Generator drains, a warm-up gate, and email's token tree** (PR #112,
  November 16, evening). Ratios are instructions, WeavePy's over
  CPython's.
  - An inlined `any(...)`, `all(...)`, `list(...)` or `tuple(...)` loop
    over a generator expression drained it in place only when the fast
    steps run its body; a body that calls a function (`any(pred(x) for x
    in xs)`) was resumed lazily, about 1,000 instructions an item. Its
    lean resume now folds the yields into the consumer, as `sum()`'s
    does: `any(...)` over 30 items ran 34,480 instructions to 12,354
    (CPython 19,519), `tuple(...)` 36,822 to 15,050 (21,752).
  - The core loop's calls of a pure leaf took a full lean activation for
    the callee's first 24 calls, so tier 2's warm compile could give
    compiled callers a direct lane. Their evaluation already counts each
    call toward that compile, as the frame JIT's leaf sites' do, so the
    gate only cost code called a few times each, such as the methods
    `dataclasses` makes for each class: `enum_dataclass_ops` 6% fewer
    instructions. It showed up as tier 2 costing the battery 1.3% of its
    instructions (`WEAVEPY_JIT=0`), while `WEAVEPY_TIER2=0`, which keeps
    the gates, cost more; a sweep over the gates that ask whether the JIT
    is on found this one. The other gates in the dunder lanes (`__eq__`,
    `__hash__`, `__lt__`) keep the wait: dropping theirs cost
    `oo_patterns` 3%, its leaf plans compiling before their field caches
    warmed.
  - `email`'s token tree reads `x.value` and `x.all_defects` over two node
    classes, each with a property. The site's getter cache held one class,
    so each switch took the full handler; it keeps two earlier getters by
    class version now, and compiled code calls a cached getter that runs
    as an activation right after the leaf attempt, past four lanes a
    property always wins over. `str(x)` of a `str` subclass's instance
    whose class keeps `str`'s own `__str__` (remembered per class version)
    is its payload, from the pure constructor lane: 1,795 instructions to
    541 (CPython 814). A tree's `value` ran 210,471 instructions to
    138,758 (62,258).
  - `dir()` gathered names into a `BTreeSet<String>`, copying each and
    allocating it again as a `str`: it now collects the dict keys' own
    strings and sorts once (`inspect.getmembers` of a class 211,206
    instructions to 190,518, CPython 136,682). `s.encode(encoding="utf-8")`
    took the codec lookup, normalizing the name each call (3,975 to 2,198,
    against 1,494), and now raises CPython's `TypeError`s for unknown or
    repeated keywords, which it ignored. A one-base class's MRO is the
    base's with the class in front, no merge (`type()` 17,599 to 16,376).
  - Where the time goes. `email`'s `HeaderRegistry` builds a new class
    with `type()` for every header it makes, so every header's lookups
    start on a cold class; WeavePy's `type()` is cheaper than CPython's
    (17,537 instructions to 121,421), but an address header still costs
    1.05 million instructions to CPython's 546,000, at 3.7 times its
    cycles. In argparse, `parse_args` runs 2,200 bytecodes and 62 Python
    calls a parse: interpreted, WeavePy spends about 150 instructions a
    bytecode to CPython's 75, and 724 a call in the core loop's call and
    return alone; compiled and warm it's 1.6 times CPython's. A plain
    `for v in gen()` loop spends 685 instructions an item to CPython's
    400, 291 of them in the resume's checks (`gen_native_next`).
  - Across seven of the worst cases (`argparse`, `email`, `configparser`,
    `enum_dataclass`, `inspect_typing`, `class_features`, `collections`;
    synchronous compiles), compiling is 8.3% of the instructions, the core
    loop's own code 10.9%, calls 10%, allocation 10.3%, attribute paths
    10.3%, and the rest is spread over hundreds of functions: the largest
    single one, `leaf_burst`, is 7.7%. Cachegrind puts `argparse_ops` at a
    3.8% instruction-cache miss rate (32.7 million misses in 858 million
    instructions); compiled code takes 1.6% of the misses and the VM's own
    code 92%, so for short cases the footprint is the interpreter's and the
    runtime's, not the JITs'. The core loop's dispatch jump mispredicts 1.9
    million times there.
  - Threads. A two-thread ping-pong through `queue.Queue` costs 173,884
    instructions and 249,454 cycles a round trip to CPython's 65,984 and
    67,867, with twice the context switches. While a second thread runs,
    every container's cell borrow takes an atomic compare-and-swap
    instead of the biased check; starting and joining a bare thread costs
    281,455 instructions to 86,833 (per-thread tables zeroed and dropped,
    the allocator's per-thread heap, the interpreter's fork).

- **Configparser's constructions, compiled patterns, and where the short
  cases spend** (PR #112, November 16, later). Ratios are instructions,
  WeavePy's over CPython's.
  - `re.match(p, s)` with a compiled pattern runs `re._compile`, which
    probes its cache with `(type(p), p, flags)` and catches the
    `KeyError`. A pattern hashed through the interpreter (a `__hash__`
    call that built and hashed a tuple), and a tuple holding one wasn't a
    key compiled code could probe, so the miss left for the core loop,
    which hashed the key again before raising. A pattern now hashes
    natively while its class keeps the native `__hash__`, and the miss
    raises in place: `re._compile(p, 0)` ran 18,402 instructions to 11,430
    (CPython 6,129), and `ConfigParser.write` 19% fewer.
  - `functools.partial(f, k=v)` left compiled code (no keyword lane for a
    Python class with a native `__new__`) and set its five slots one probe
    at a time: 8,338 instructions to 5,749 (2,216). `for k in mapping`
    over an instance whose `__iter__` is a Python function left too; it's
    called directly now, its result checked as `iter()` checks it (5,812
    to 2,814, against 1,786). Together, a `SectionProxy` ran 58,882 to
    47,197 (24,155).
  - A value type's subclass with a Python `__new__` (`configparser`'s
    `_Line(str)`) went through the generic construction, with `__new__`
    and `__init__` each a nested run: it now takes the inline activations
    a plain class's does (10,000 instructions to 5,435, CPython 4,063).
    The configparser case ran 7% fewer instructions.
  - `(x,) * n` and `[x] * n` of a short sequence repeat in place in
    compiled code and the core loop (argparse's metavar formatter left 13
    times a parse).
  - `dataclasses.replace` ends in `self.__class__(**changes)`, which had
    no lane for a class: it left compiled code and took the generic call.
    The mapping's keywords now bind to `__init__` as a keyword call's do,
    and the call runs inline (27,452 instructions to 19,239, CPython
    11,984; cycles 3.9 times CPython's to 2.1). The keyword and mapping
    constructions share one body.
  - `super(C, obj).__class__` built the proxy's dict one probe at a time,
    and the class read, finding the proxy's last reference on the stack,
    declined to release it and took the attribute miss path: it releases
    it now, a queued finalizer running before the next instruction
    (4,269 instructions to 1,785, CPython 1,236).
  - A `list` or `tuple` subclass's `self[0]` (`email`'s `TokenList`) and
    `for entry in os.scandir(...)` (`glob`) were slow steps; they read the
    payload and step the iterator in place. Branch relaxation in the code
    generator found each branch's place by binary search on every pass:
    32% less of the compiles' finishing work.
  - The battery stands at 1.233 times CPython's instructions on quick
    builds (1.237 this morning): `class_features` ran 10% fewer,
    `configparser_ops` 8%, `enum_dataclass_ops` 5%, `email_html_ops` 3%.
  - Why the short cases trail. Argparse's case runs each operation 180
    times. CPython's instructions an iteration are flat from the first
    (1.5 million); WeavePy's fall from 5.6 million over the first 20 to
    2.3 million after 600, with the frame JIT still compiling functions
    for the first time after 300 iterations (functions run once an
    iteration reach the threshold late). Turning either JIT tier off, or
    both, leaves the case's instructions and time where they are: the
    gap is the interpreter and the runtime. Even warm, an iteration takes
    2.3 times CPython's cycles on 1.5 times its instructions: cachegrind
    finds 5% of instructions missing the instruction cache and 13% of
    conditional branches mispredicted, both spread over the interpreter,
    the helpers and compiled code. Tier 2 analyzed 144 functions in the
    case and compiled 11; the rejections (`dynamic call (loop-free)`
    after a full analysis, and probe misses that carve loop by loop) took
    most of its 44 ms of analysis, about 64 million instructions.
    And calls from native code into Python (`map(partial(cls, k=v), xs)`)
    cost about 1,200 instructions of nested-run overhead each, with
    keyword names copied to `String`s at every hop: 11,300 instructions an
    item to CPython's 6,200.

- **Builtin subclasses, generator steps, and a misread fixture gate** (PR
  #112, November 16). Ratios are instructions, WeavePy's over CPython's.
  - The local fixture A/B tools ran every bench fixture at a work size of
    one, so a tier-2 policy that weighed a loop's dynamic calls three times
    read even locally and cost `nbody` 35% (the bench gate flagged it 41%
    to 56% slower on all three platforms). The policy is reverted, and the
    tools take the gate's work sizes from `fixtures.rs`.
  - `email`'s header parser builds `TokenList`, a `list` subclass, and
    `Terminal`, a `str` subclass, and runs generator expressions over them.
    `super().__init__()` reaching `list.__init__` or `set.__init__` left
    compiled code for the core loop on every call (only `dict.__init__`
    was admitted), `GET_ITER` of a list subclass left too, a property read
    in a generator's fast step declined outright although a pure getter
    runs no activation, and `TO_BOOL` of a `str` subclass left because the
    native truth admitted only one kind of builtin `__len__`. With those
    fixed, and attribute sites remembering the pure getter they last ran,
    a `TokenList()` ran 11,607 instructions to 5,375 (CPython 3,296),
    `TokenList.value` 35,107 to 13,154 (6,339), and the email case 12%
    fewer.
  - An explicit `super(C, obj)` as a value built through every call lane
    (5,540 instructions to 2,224 against CPython's 979), and its
    `__class__` took the generic attribute path (9,790 to 3,951).
  - `object.__new__` walked a builtin subclass's MRO five times a call; one
    walk now answers all of its questions, memoized by class version.
    `os.stat` laid its result's nineteen fields into a dict one probe at a
    time and read ten back by name (13,457 instructions to 9,272).
  - Objects whose `__dict__` was published (`copy`, `pickle`, `vars()`,
    and `dir()`, which configparser's `ConverterMapping` runs on its
    parser) lost compiled code's field reads: every attribute read went
    the whole miss path, about 800 instructions. `dir()` no longer
    publishes, and attribute sites remember where a name sat in a
    published dict (two reads of a copied object: 1,875 instructions to
    509, CPython 896). Class attributes read through an instance now
    memoize objects without `__get__` too (configparser's compiled
    patterns), and native `re` objects lay their slots over their
    classes' own layouts. `ConfigParser.read_string` ran 10% fewer
    instructions, `ConfigParser.get` 20%.
  - `typing`'s subscripts (`List[int]`, `Optional[str]`) went through
    `_tp_cache`, whose `f(*args, **kwds)` forward to an `lru_cache`
    wrapper had no lane in compiled code, whose cache probe hashed only
    builtin scalars, and whose subscript site, compiled before the core
    loop ran it, had no direct `__getitem__` call: `typing.Optional[str]`
    ran 13,031 instructions to 3,164 (CPython 2,683).
  - The frame JIT now takes code tier 2 failed to compile three times
    (argparse's `_parse_known_args` had stayed interpreted for good), and
    `ref.__new__` and `_sre.exec_match` over a `str` run in place (a
    100-entry `WeakValueDictionary`: 1,241,587 instructions to 877,688).
  - Where compiled code still left for the core loop, per site: an
    exception's `args` (its own slot layout), an f-string's `!r` of a
    list, a generator expression's dict view at its end, an exhausted
    tuple of objects (enum's `for flag in self, other`), and an `IntFlag`
    operator (a builtin subclass's Python method). Enum flag operations
    ran 14% fewer instructions, a dataclass's `repr` 25%,
    `dataclasses.asdict` 24%, `e.args` 44%.
  - Native helpers: `binascii.hexlify` ran a branch and a growing push a
    digit (33 instructions a byte, now under CPython's), and `upper()`,
    `lower()` and `casefold()` sent every character of non-ASCII text
    through the Unicode tables (a mixed 400-character string: 36% fewer
    instructions).
  - Tried and dropped: native `LOAD_GLOBAL` hits in compiled code (the
    helper costs as much as its guards would in line), native reads of
    polymorphic split fields (their IR pushed `deltablue`'s hot functions
    over the inline budget), and a Linux-only symbol order (the release
    build's fat LTO renames most of what the profiles name; start-up RSS
    moved 2%), and a lower frame-JIT threshold (60: the battery ran 1% more
    instructions). The battery stands at 1.252 times CPython's
    instructions on quick builds, against 1.285 at the start of the day;
    `class_features` ran 21% fewer instructions, `email_html_ops` 13%,
    `configparser_ops` 8%, `enum_dataclass_ops` 7%.

- **Tier 2's wasted work, a start-up deadlock, and more cliffs** (PR #112,
  November 15). Ratios are instructions, WeavePy's over CPython's unless
  stated, with synchronous compiles.
  - Tier 2 cost the everyday battery more than it gave it: with tier 2
    off, the battery ran 2% fewer instructions, and no case ran more than
    3% more. Three causes, each fixed. The analysis found each pc's
    innermost loop by searching the whole loop forest per pc, once per
    analysis and carving step, which made a failed attempt on a big
    function expensive (the argparse case ran 13% more instructions with
    tier 2 than without; now the two are even). A recompile at a loop the
    compiled frame couldn't enter dropped the frame first, and when the new
    analysis missed its probes the code went cold and compiled the same
    frame again on the next call (difflib's `find_longest_match`, four
    compiles a run, 7% of the case). And the frame JIT leaves code with
    loops to tier 2, which left two kinds of code interpreted for good:
    code whose call entry tier 2 had already missed (it never attempts
    that entry again; `urllib.parse._checknetloc` ran interpreted on every
    call) and compiled code whose activations mostly side-exit or fail
    their entry guards, which waited for absolute budgets of 64. Call heat
    now goes to the frame JIT once tier 2 has missed the call entry and
    the code has got hot that way 128 times with none of its loops run
    (taking it at the first such heat cost raytrace 8%: `Scene.trace`'s
    loop runs only for rays that hit something, which the first rows
    don't, and tier 2 compiles that loop by OSR later), and compiled code
    retires once its misses reach 16 and outnumber its finished native
    runs two to one. With tier 2 off the battery now runs
    0.8% fewer instructions instead of 2%; the enum and dataclass case (8%)
    and the threading and queue case (6%) are what's left. Tier 2 makes a
    loop's dynamic calls through general helpers where the frame JIT runs
    a Python callee in line (a keyword call in a range loop: 1,080
    instructions an iteration under tier 2, 265 under the frame JIT), but
    weighing those calls three times in the generic share cost the
    `nbody` fixture 35% and `generators` 16%: a driver loop the frame JIT
    takes runs its callee's float loop there too, where tier 2 entered it
    by OSR. Still open: a share of 10% instead of 20% would send more loops
    to the frame JIT (the battery 0.4% fewer instructions, the suite even),
    but there a Python `__eq__` that a native instance-dict lookup runs
    sees the wrong caller frame in an activation's first lookup: the core
    loop publishes its activation only before the calls it makes itself.
  - `os.environ.get(name)` and `name in os.environ` read the backing store.
    `Mapping`'s versions find a missing variable through `__getitem__`,
    which raises and catches two `KeyError`s, and programs probe unset
    variables constantly (argparse's color and gettext checks probe 22 for
    each parser): a miss is 0.31 of CPython's instructions instead of 2.2
    times. An `ArgumentParser()` went from 2.66 to 1.96.
  - Natively built instances (a `re.Match`, a `Decimal`, a `datetime`, an
    ElementTree iterator) get their slots at birth instead of an all-unset
    block that was dropped at once: an allocation, a fill and a free less
    per object. A trivial `re.match` went from 1.25 to 0.92.
  - `super().__repr__()` and the other names WeavePy keeps outside the type
    dicts (`__str__`, `__dir__`, `type.mro`, `__prepare__`, the builtin
    bases' dunders) resolve through `LOAD_SUPER_ATTR`'s direct path instead
    of building the `super` proxy and reading it back: 5.2 to 2.2.
  - Builtin subclasses. A `str`, `int`, `float`, `complex`, `bytes` or
    `tuple` subclass's `__slots__` are laid out as `object`'s are: any
    builtin base but `object` kept members in the keyed form, which
    compiled code never reads in line, so each member read of a
    `configparser` `_Line` (a `str` subclass) took the attribute miss path
    (3.40 to 0.41). Constructing a builtin subclass's instance asks the
    type cache whether `__init__` is overridden instead of probing each
    class dict with a fresh key, and the collector's "not due yet" answer
    comes from one load (a `str` subclass's construction, 4.1 to 3.4).
  - `yield from` a range, tuple or list iterator steps it in place: the
    core loop's `SEND` took the full step for any delegate but a
    generator or an asyncio future, so every item went through the
    general handler (`yield from range(100)`, 3.40 to 1.27). A list's end
    keeps the general path, since it detaches the list and may free a
    subclass's owner.
  - Smaller ones: `object.__setattr__(self, name, value)` (a frozen
    dataclass's `__init__`) passes the name object through a per-thread
    memo to the intern pool instead of copying and re-interning its text,
    and a method site keeps a builtin type's unbound or class method
    (`object.__setattr__`, `dict.fromkeys`) for its version; `lru_cache`
    keys holding a plain instance or a user class take the native lookup
    (`typing`'s `_tp_cache`); `OrderedDict.__setitem__` called as a method
    settles through its leaf half; a `weakref.ref` subclass's instances
    share the class's `__call__` and `__repr__` instead of two closures
    each (a `KeyedRef` per `WeakValueDictionary` item); and a thread's
    interpreter fork takes its parent's leaf builtin table instead of
    rebuilding it (a thread's start and join, about 10% fewer
    instructions).
  - Fixed: a process's first thread could deadlock at start-up. The thread
    that revokes the cell bias spun, holding the GIL, until the first
    thread's lock-free guards drained; a count that never drained hung
    torch's DataLoader on macOS (its first queue feeder thread never
    reached Python code), and the ecosystem shard ran out its 30 minutes.
    While the GIL guards every cell the revoker can't race a guard holder,
    so past 50 ms it goes on. A temporary torch-only CI job found it: the
    ecosystem harness now sends a timed-out probe `SIGABRT` first, so a
    probe with `faulthandler` on dumps every thread, and keeps the output's
    tail in the row's reason.
  - Fixed: `reversed()` of an iterator, a set or a native adapter raises
    `TypeError`, as CPython's does; it read the source to the end first,
    so `reversed(itertools.count())` hung.
  - Looked at and left: an explicit `super` object (`super().__class__`,
    which CPython doesn't compile to `LOAD_SUPER_ATTR` either) is about 8
    times CPython's, through a dozen general layers, and rare; setting an
    `EmailMessage` header is 3.4 times CPython's, a flat profile of
    polymorphic attribute sites and frames with nothing dominant.

- **Threads that have exited, lock hand-offs, and more cliffs** (PR #112,
  November 15). Ratios are WeavePy's instructions over CPython's, before
  and after, with synchronous compiles.
  - Single-thread reference counting comes back. Starting any thread made
    reference counts atomic and cell borrows locked for the rest of the
    process, and frames register before every native body so other
    threads can look. A `queue.Queue` put and get after one finished
    thread cost 26,500 instructions instead of 16,000. A `join()` now
    joins the OS threads of the workers that have finished, and once none
    is left (and no thread the VM didn't start ever took the GIL) the
    joining thread restores the bias. The everyday battery runs every
    case in one process, so the six cases after `threading_queue_ops`
    paid for it: by wall time on quick builds, `asyncio_ops` 0.69 of the
    earlier build's, `print_to_buffer` 0.74, `weakref_gc_ops` 0.79,
    `sqlite_ops` 0.80, `inspect_typing_ops` 0.81.
  - Code that runs while a second thread is alive. Every release that
    wasn't the last took the last owner's checks out of line, compiled
    calls that bind defaults weren't entered directly, a direct call's
    return released through the slow path, and lazily running frames
    registered before every native body in case another thread looked.
    Releases that aren't the last are now one locked update, the direct
    call protocol makes locked updates instead of declining, and frames
    register first only for a watchdog that reads them without the GIL:
    every release of the GIL (C code's `PyEval_SaveThread` included)
    settles them first. A queue put and get with an idle second thread
    alive: 26,430 instructions to 18,695 (16,380 with none, CPython's
    11,800). `threading_queue_ops` 1.82 to 1.64.
  - Lock hand-offs. A contended acquire took the lock as soon as it was
    free, while the GIL holder ran on; the holder then blocked at its next
    acquire of the same lock, so a producer and a consumer sharing a
    queue's mutex switched threads at every operation (34,000 context
    switches for 60,000 items against CPython's 45). The waiter now waits
    for the lock to come free with the GIL released and takes it only
    once the GIL is back, as CPython's does. `threading_queue_ops` 2.79 to
    1.82.
  - `yield from` two levels deep. The direct chain step declined a
    delegate whose own body no fast step runs, though a delegate resting
    in a `yield from` of its own steps without running its body, so each
    level resumed as an activation: 4.45 to 1.71 (one level was 1.85,
    three or more 1.0 or less).
  - A sweep of common idioms (`target/mb/idioms.py`-style loops, one
    function a case) found `datetime.datetime.now()` at 6.1 times
    CPython's instructions: `_pydatetime` ran `fromtimestamp` in Python
    (`time.localtime()` unpacked, the constructor, and the fold probe's two
    more `localtime` calls and datetime arithmetic). `now`, `fromtimestamp`
    and `date.today` are native for the exact classes with no `tzinfo` or
    an exact `timezone`, following `_fromtimestamp` step for step, with
    results identical to the Python methods' across DST gaps and folds in
    eight zones, and bound by the dispatch loop without the descriptor:
    `now()` 6.14 to 1.15, `date.today()` 0.56. f-string fields with a
    format spec left compiled code for the core loop at every field, and
    the formatter rendered `str(value)` before reading the spec:
    `f"{x:.2f}"` 1.49 to 0.46. `dict((k, v) for ...)` copied each pair into
    a vector and set up a key-comparison scope per insert: 1.40 to 1.01.
    `str.startswith` of a tuple took the generic call; a method read off a
    built-in value hashed its name into the method memo at every call (164
    instructions, 68 with a per-thread cache of each call site's last
    answer); `zip` of three to eight sequences stepped each source through
    the general checks (2.41 to 2.17).
  - Two more idiom sweeps (about 90 operations: binary formats, hashing,
    iteration helpers, application-level library calls). The cliffs, with
    their ratios before and after: `struct.pack` 4.30 to about 1.0 (a
    Python function forwarding `*v` to the packer, which copied and
    SipHashed the format text each call; now a native that packs plain
    values in place and calls the Python function for anything else);
    unpacking a `namedtuple` 4.27 to 0.96 (compiled code left for the core
    loop, which iterated the tuple subclass); `str.format_map` 3.72 to
    1.17 (always the interpreter's format engine, by a generic call);
    `list(reversed(xs))` 2.11 to 1.08 and `xs[::-1]` 1.94 to 1.10;
    `next(itertools.count())` 1.90 to 0.90 (`next` wasn't a leaf);
    `md5(b).hexdigest()` 2.06 to 1.53 (each byte formatted through
    `core::fmt`); a `csv` writer's `writerow` reading the dialect's
    attributes by name every row; a sort key's native `__call__` looked
    up per item; `heapq` fetching the interpreter before comparisons that
    don't need it.
  - Python dunders from native code. `str(x)`, `len(x)`, f-string
    formatting and `x in obj` of a plain instance call the class's
    `__str__`, `__len__` or `__contains__` without a bound method, in
    place when it's a pure leaf; a class without `__format__` is cached as
    such. The frame JIT's fused `len(local)` read declined instances, so
    each `len(obj)` reran the whole global load. `str(t)` 2.14 to 1.03,
    `f"{t}"` 2.31 to 1.36, `len(t)` 1.43 to 1.05, `3 in obj` 1.86 to
    0.68.
  - Smaller ones: a Python `__next__` called without a bound method by
    `for` and `next()` (and `iter()` of a builtin iterator subclass's
    instance is the instance, which fixed a subclass's `__next__` being
    skipped); `BUILD_SLICE` and slice subscripts in pure leaves; native
    `re.Pattern` hashing and equality; a keyword leaf half for
    `bytes.translate`; `list.sort()`'s leaf half comparing strings and
    ints directly; a property with a native getter read in the compiled
    attribute site.
  - The PGO training runs the everyday battery too (`tools/pgo/train.sh`),
    its profile merged with the rest rather than into the order file's
    hot group: the library paths it runs get branch weights and inlining.
    Two builds of one commit: the battery at 0.96 and 0.98 of the other's
    time over two runs, the suite at 1.000.
  - Fixed on the way: a method leaf called unbound with no receiver
    (`list.pop()`) indexed an empty argument list and panicked
    (`test_types.test_call_unbound_crash`).
  - Tried and dropped: `LOAD_GLOBAL`'s cache hit emitted in line. A loop
    reading a module global went from 182 instructions an iteration to
    116, but in real code (`dataclasses.asdict`, whose 35 global reads a
    call were all helper calls) the in-line guards cost what the helper
    did, for more code.

- **Operation-level cliffs in the everyday battery** (PR #112, November
  14). Each case broken into single operations, each operation's
  instructions counted against CPython's with synchronous compiles
  (`WEAVEPY_FRAME_JIT_SYNC=1`), and the outliers profiled in the
  container. Ratios are WeavePy's instructions over CPython's, before and
  after.
  - `bytes`. Methods read their receiver in place instead of copying it;
    a short search skips `memmem`'s set-up (`replace` scanned with a
    `memcmp` at every position); slices, indexing, plain `%` formatting,
    `bytes(n)` and `bytearray(b)` have fast paths. `replace` 3.08 to
    1.13, `b[5:20]` 3.08 to 0.93, `b"%d:%s" % args` 2.69 to 1.44,
    `bytes(10)` 2.60 to 0.78.
  - `datetime`. `astimezone` ran `_pydatetime`'s local-time search in
    Python (six or seven `time.localtime` calls and datetime arithmetic);
    `replace`, `timestamp` and `astimezone` are now native for exact
    classes with no `tzinfo` or a fixed-offset `timezone`, following
    `_mktime` and `_local_timezone` step for step, with results identical
    to the Python methods' across DST gaps and folds in five zones.
    `astimezone(utc)` 9.32 to 0.86.
  - `OSError`. Its family's builtin `__init__` kept every construction
    off the leaf path; the leaf path's instance already holds what that
    `__init__` sets. `OSError(errno, msg)` 6.22 to 1.98. `gettext`
    raises and catches one per catalog lookup, about 50 per
    `argparse.ArgumentParser()`.
  - Dunder reads by name. `getattr(cls, name)` and `hasattr(cls, name)`
    declined every dunder off a short list, so `dataclasses`'
    `hasattr(type(obj), "__dataclass_fields__")` took the full
    type-attribute path; a dunder `type` doesn't define and the full path
    doesn't synthesize now resolves in the class's MRO. 6.06 to 1.51.
  - Comparison methods resolved once. `x in xs` and sorting instances of
    one class with a Python `__eq__` or `__lt__` went through the whole
    rich-comparison dispatch per element; the method is now resolved once
    per scan or sort. `x in xs` 2.14 to 1.55, sorting 1.51 to 0.90.
  - Builtins called through the generic path. A native function compiled
    code calls without a leaf registration leaves for the interpreter's
    general call, about 2,500 instructions. `WEAVEPY_BURST_STATS`'
    "generic call" lines, summed over the battery minus an empty run,
    rank them; those whose plain shapes run no code now have leaf halves:
    `os.urandom`, `int.from_bytes` (one builtin per thread instead of a
    fresh one per read), `binascii.hexlify`, `round`, `repr` of scalars,
    `list.sort()` of strings or numbers, `weakref.ref.__init__`, and
    `str`, `tuple` and `int` `__new__` of a value of the type. A builtin
    method read off its type (`str.upper`) is a receiver-checking shim,
    which now takes the method's leaf kind. `secrets.token_hex(8)` 2.29
    to 0.97, `f = str.upper; f(s)` 2.49 to 0.96.
  - Smaller ones: `weakref.ref(x)` as a pure constructor (3.19 to 1.53);
    `dict(zip(xs, ys))` and `dict(d)` built directly (2.42 to 0.95);
    `functools.partial` callbacks unwrapped in `map` (5.18 to 1.09);
    `itertools.chain` of ranges drained at once (2.20 to 0.36); a
    property read through `getattr` in the leaf lane (3.36 to 1.03);
    `type(o).__name__` remembered under `ABCMeta` (3.45 to 0.56); the
    csv writer's dialect read once per `writerows` and plain fields
    copied whole (2.26 to 1.52); `os.stat`'s field names shared through
    a per-thread cache of literal strings (1.53 to 1.40); `json.dumps`'s
    `sort_keys` sorting `str` keys in place; a thread's type cache taken
    from zeroed memory, and leaf-builtin registrations no longer making
    every interpreter rebuild its map.
  - Tried and dropped: leaving loops whose work is Python calls on
    objects to the frame JIT. It cut one shape 4x (2,470 instructions an
    iteration to 573) and was neutral on the suite and the battery, but
    it handed loops whose calls tier 2 makes natively to the frame JIT,
    and the bench gate read `nbody` at 1.6 times its base.

- **Comparison methods, descriptors, thread-locals and queues** (this PR,
  November 13). The everyday battery's class and thread cases, taken one
  operation at a time:
  - Comparison methods. A `COMPARE_OP` whose left operand's class has a
    Python `__eq__`, `__lt__` or other comparison method ran it as a
    nested general call unless the body was a pure leaf. Compiled code
    now calls a method that has native code as a direct activation, the
    way `BINARY_OP` calls an operator method. The operands wait on the
    caller's stack under the call, so `NotImplemented` goes on to the
    reflected method, identity or the `TypeError` without the method
    running twice, and the instruction's fused `TO_BOOL` takes the truth
    of an answer that isn't a `bool`. `NotImplemented` against `None`, a
    number or a string is settled in the helper (`x == None` for a
    dataclass). `a == b` with a dataclass-shaped `__eq__`: 6,860 to
    2,200 instructions (CPython 1,920); a dataclass's `==` 5,190 to
    2,070 (1,980) and `<` 6,470 to 2,320 (2,020); `a == None` 4,780 to
    1,450 (1,060).
  - The same bodies elsewhere. Two tuples built for a comparison left
    compiled code every time (the helper answered only for operands
    something else still held): `(a.x, a.y) == (b.x, b.y)` 2,040 to
    1,040 instructions (1,010). `x.__class__` is one helper call, in
    inlined bodies too, where it took the attribute-miss path at about
    700 instructions a read: `a.__class__ is b.__class__` 640 to 360
    (330), and a plain call of the `__eq__` body above 3,990 to 1,550
    (1,410), `a + b` with that body 4,650 to 1,520 (1,770).
  - Python descriptors. A data descriptor written in Python has its
    `__get__` called directly from the compiled attribute site, where
    the read went through the miss path, the property path and the core
    loop's lane first: `Color.RED.name` 3,810 to 1,790 instructions
    (1,500).
  - Enum classes. A metaclass's `__getitem__` is called directly from
    the compiled subscript site, and a class's own containers read
    through a class under a metaclass (`cls._member_map_`) are
    remembered per site under both versions: `Color["RED"]` 3,470 to
    1,480 instructions (610), `Color(1)` 6,270 to 4,660 (2,670).
  - `threading.local`. Its attribute hooks are builtins. Each thread
    remembers, weakly, the namespace the shim gave it for a `local`
    object, so only a thread's first touch runs Python; compiled code
    calls the read hook in place. A read 4,330 to 1,020 instructions
    (850), a store 5,650 to 2,260 (960).
  - `queue.SimpleQueue`. `get`, `get_nowait` and `put_nowait` are
    builtins beside `put`, and all of them read the queue's fields and
    its deque in place instead of through six general attribute reads a
    call. Put and get 13,850 to 3,040 instructions (900), the `nowait`
    pair 19,100 to 3,140 (800). An empty queue or a timeout still goes
    to the shim's Python.
  - `datetime` methods written in Python. `astimezone()` took 333,000
    instructions a call (CPython 24,500). `_pydatetime`'s methods read
    `self._year`, `self._tzinfo` and the rest by their slot names, and a
    natively packed value has no slot to read, so some fifty reads a
    call missed every compiled path and took the general handler. The
    native field read serves the slot names as it serves the public ones:
    337,000 to 200,000 instructions, `replace(tzinfo=...).timestamp()`
    15,500 to 11,900 (4,700), and the battery's datetime case retires
    27% fewer. What's left of `astimezone` is the Python around seven
    `localtime` calls, with no single cost past 10%.
  - A regression sweep of the battery by instruction count, with the
    compiler synchronous so that a background compile's timing doesn't
    move a case (it moved `bytes_ops` by 5% between builds that are
    identical with it synchronous), found two regressions from earlier
    in this PR. A compiled attribute site asked on every miss whether its
    read was a Python descriptor's (it asks once a class version now),
    and `set(xs)` of a long list went through the pure-constructor path,
    which built the set unsized: 142,800 instructions against 116,600
    before for `set(xs) & set(ys)` of 300 and 200 ints (119,600 now; the
    path sizes its set and leaves inputs past 64 items to the general
    constructor). Left alone: `xs.sort(key=lambda x: -x)` retires 4%
    more than at the start of the phase (179,000 against 172,700 for 300
    items; CPython 199,800).
  - A review of the PR found that the first of those two fixes had
    switched the descriptor call off. The site remembered "no descriptor
    here" for the class's version whenever the direct call declined, and
    the first call always declines, because the `__get__` it warms has no
    native code yet: `Color.RED.name` was back at 3,880 instructions a
    read at `4e230310`, which is the build the battery figures above were
    measured on. The site now remembers only a lookup that finds no such
    descriptor: 1,760 (CPython 1,510), and a sweep of the battery against
    the build before shows no case more than 1.5% up. The same review led
    to four more changes. A module loaded from a file before
    `importlib.machinery` is (a `-c` program's own imports) gets its
    `__spec__` and `__loader__` when its namespace is handed out as a
    dict (`vars(m)`, `m.__dict__`, `globals()`, `dir(m)`), where
    `'__spec__' in vars(m)` had become false; a program that never asks
    still skips the 4.9 ms. A text stream's `read(n)` counts decoded
    characters for every codec: it took a Latin-1 `\xe9` for the lead
    byte of a three-byte character, split a Shift JIS character in two,
    counted a byte-order mark, and read `a\r\nb` as `a\n\nb` when two
    `read(2)` calls split the `\r\n`, all since before this PR (16,200
    generated read sequences over 18 codecs now match CPython). The
    attribute hooks called from compiled sites are handed the code
    object's own name string, not a new one a call, and the `Arc`
    allocation's layout is worked out in one place for the five paths
    that free one by hand.
  - Fixed on the way, each found by a new test checked against CPython:
    `COMPARE_OP` releases its right operand first, as CPython does (two
    dying temporaries' finalizers show the order); a pure-leaf
    comparison whose operand died with a finalizer ran it late; a class
    that gains or loses `__get__`, `__set__` or `__delete__` after its
    instances are other classes' attributes left stale instance-field
    caches behind (every class's version moves now: CPython's
    specializer refuses such descriptors instead); a `threading.local`
    subclass ran `__init__` twice on the creating thread.
- **File objects, standard streams and the first everyday cliffs** (this
  PR, November 12 and 13). Found by timing ordinary scripts instead of
  the suite:
  - Buffered reads. A line read took one `read(2)` per byte. Lines now
    come out of a read-ahead the backend fills a block at a time (any
    stream but a raw `FileIO`); a seekable descriptor gets the unread
    bytes back before anything else looks at its offset, `tell()`
    subtracts them, and a pipe keeps them parked. `StringIO` and
    `BytesIO` scan their buffer in place. Reading 20,000 lines: 1,049 ms
    to 2.7 ms (CPython 2.9).
  - Buffered writes. Text files and read/write binary files hold their
    writes as binary writers already did; a text stream on a terminal or
    opened with `buffering=1` flushes at each line end. Streams still
    holding bytes at shutdown are flushed then (a file kept alive by a
    reference cycle lost its tail before). Writing 20,000 lines: 72 ms
    to 2.1 ms (CPython 1.6).
  - Standard output holds a 128 KiB block when it isn't a terminal, as
    CPython's does, flushed at `flush()`, by `input()`, after each
    interactive statement and at exit. 300,000 `print` calls into a
    file: 1.38 s to 0.23 s (CPython 0.20). A broken pipe now reports as
    in CPython (`Exception ignored while flushing sys.stdout`, status
    120). `sys.stdin` iteration: 0.39 s to 0.10 s for 300,000 lines.
  - Lines and writes handed over in place. A stream works out once what
    its encoding, error handler and newline mode mean; a line whole in
    the buffer is copied out once with no decoder, without publishing
    the loop's frame, and `write()` appends to a buffer that already
    holds writes. Both are leaf halves, and a leaf site now serves a
    bound method held in a local (`write = f.write`). Per line, less the
    loop: iterating a text file 960 instructions (CPython 838),
    `f.write(s)` 556 (579), `print(a, b, file=f)` 4,054 (5,214). Text
    `read(n)` read a byte per call: 39,000 to 2,150 for five characters
    (1,200).
  - The shapes those halves declined, and what a decline cost. A leaf
    whose fast half declines used to fall to the full call handler,
    where an unregistered builtin's body runs in the core loop's lane:
    registering `write` and `readline` halves made every stream they
    didn't cover slower (a CRLF file's `readline()` 3,630 to 5,620
    instructions, a latin-1 file's `write()` 4,330 to 5,820). A declined
    leaf now runs its body through the lane, and the halves cover what
    they declined: line ends of every kind under every newline mode
    (translated and tallied in place), latin-1 and ASCII text, writes
    whose `\n` becomes `\r\n` or `\r`, and `readline(limit)`. A CRLF
    `readline()` is 1,510 instructions (CPython 1,040), a latin-1
    `write()` 990 (990), a `newline="\r\n"` `write()` 1,090 (2,670).
    A text `readline(n)` also counts characters now, as CPython's does;
    it counted bytes, and a limit inside a multi-byte character raised
    `UnicodeDecodeError`.
  - `os.DirEntry` built seven closures per entry and ran a `stat` for
    every `is_dir()`, `is_file()` and `is_symlink()`. Its methods are
    the type's, it answers from the directory read's `d_type`, and it
    keeps the `stat()` results it has fetched. `os.scandir` and
    `os.walk`: 4.3 to 1.5 times CPython's instructions, and no `stat`
    per entry.
  - A native method under a dunder name read through an instance
    (`lock.__enter__`) took the full attribute path every time, which is
    what `threading.Condition` does on each `with`, under every
    `queue.Queue` and `threading.Event`. `lock.__enter__()` 4,415 to 375
    instructions (CPython 730), `with cond:` 13,050 to 4,600 (2,400), a
    queue's put and get 49,600 to 32,200 (11,800).
  - Attribute hooks. A class's Python `__getattribute__`, or its
    `__getattr__` once the default lookup certainly misses, runs as an
    inline activation (CPython's `LOAD_ATTR_GETATTRIBUTE_OVERRIDDEN`),
    and `object.__getattribute__(obj, name)` has a leaf half for a plain
    instance's own attributes and slots. A constant hook 3,466 to 1,845
    instructions (CPython 590), one that delegates to
    `object.__getattribute__` 9,844 to 2,786 (1,240), the bare call
    4,019 to 657 (950), a `threading.local` read 11,400 to 4,160 (740).
    A Python `__setattr__` runs inline the same way (6,790 to 5,190
    against 2,000: what's left is the `object.__setattr__` call inside
    it, which still takes the general path).
  - `cls.__name__` and `cls.__module__` are remembered at a compiled
    site for the class's version: 1,180 to 200 instructions (CPython
    440), `type(obj).__name__` 1,446 to 496 (672).
  - `obj.__class__` took the general attribute path at a compiled site:
    1,360 to 438 instructions (CPython 433), and `other.__class__ is
    self.__class__` 2,507 to 681 (363). A tuple or list holding lists
    compares natively, as ones holding only scalars and tuples did:
    `(1, 2, []) == (1, 2, [])` 2,819 to 627 (580). Both are in every
    dataclass comparison (`==` 6,820 to 5,230 against 1,910: the rest is
    the `__eq__` call itself, which only a pure-leaf body avoids).
  - Zero-argument `super().name` was fast only for plain methods. A
    plain value a base class holds is read in place (5,540 to 1,630
    instructions against CPython's 1,020) and a class method is bound to
    the receiver's class in place, from an instance method or a class
    method (`super().create()` 6,970 to 2,640 against 1,710). A property
    through `super()` still takes the full path (6,370 against 1,190).
  - Float keys and plain tuples. A dict or set probe by a finite float
    takes the native probe that `str` and small `int` keys had (`d[2.5]`
    2,455 to 1,050 instructions against 600; a compiled site still
    leaves for the core loop to do it), and `hash()` of a tuple of any
    plain scalars, or of `bytes`, is a leaf (`hash((1, 2.5))` 1,386 to
    500 against 580, `hash(b"...")` 1,497 to 370 against 560).
  - Builtin constructors at a call site. A sweep of every builtin called
    with plain arguments found the ones still taking the general call:
    `bool(container)` 3,020 to 860 instructions (CPython 910),
    `slice(a, b)` 3,070 to 1,060 (1,160), `set(xs)` 3,510 to 1,980
    (1,640), `frozenset(xs)` 4,110 to 2,490 (1,660), `vars(obj)` 4,520
    to 905 (1,390), `pow(b, e, m)` 9,020 to 700 (1,290). Still general:
    `globals()` 7.9 times CPython, `object()` 3.4, `bytes(n)` 3,
    `dict(a=1)` and `dict(d)` 2.9 and 2.6, `setattr` 2.4. (A leaf half
    that declines costs more than no leaf half: the call then takes the
    general path, not the native-body lane. `pow`'s covers every plain
    numeric shape for that reason. It also fixed `pow(10.0, 400)`, which
    returned `inf` where `10.0 ** 400` raised `OverflowError`.)
  - A metaclass's Python `__getitem__` (`Color["RED"]`) runs as an
    inline activation, as an instance's class's does (3,860 to 3,465
    against 620: its body's `cls._member_map_` read and the exit from
    compiled code to reach it are what's left).
  - The csv reader re-read its dialect's eight attributes for every
    row, allocated a key string per state access, and stepped a
    character at a time: 3.4 to 2.0 times CPython.
  - Also: `input()` flushes standard output whether or not it has a
    prompt, and a read to the end after a sized read no longer stops at
    what was read ahead (both found by CPython's tests once output was
    buffered).
- **Everyday shapes the suite doesn't run** (this PR, November 12). The
  33 workloads are tuned to: the general interpreter's `step` is under
  0.25% of any of them. `tools/pybench/microops.py --instructions
  --locals` runs 153 single operations, and there WeavePy's geometric
  mean is 0.97 of CPython's instructions with 61 operations above 1.3
  (see "What the measurements say"). Fixed so far:
  - Keyword calls of native callees. A builtin type's method called with
    keywords (`xs.sort(reverse=True)`, `s.split(maxsplit=1)`) or a builtin
    type (`int(s, base=2)`, `enumerate(xs, start=1)`) left compiled code
    for the general interpreter on every call: 3,700 instructions for the
    `sort` against CPython's 1,080. The builtin keyword lane
    (`Interpreter::core_builtin_kw_lane`) takes them as it took builtin
    functions, and keeps its keyword pairs in a pooled vector whose name
    strings a site's next call finds already written (it allocated a
    `String` per keyword per call). On a build without PGO the `sort` now
    takes 2,540 instructions, `split` 2,780 (3,940), `min(xs, key=abs)`
    3,270 (4,240). The rest is the general call's dispatch by builtin
    name and the natives' own argument handling.
  - Tier 2 kept loops it ran badly. It didn't count a keyword call of a
    class or of a native callee against a loop, on the premise that tier
    1 paid the same generic binder. The frame JIT has since learned to
    bind a class's `__init__` directly and to run native keyword calls in
    place, so a loop of `Point(i, y=2, z=3)` stayed in tier 2 at 7,100
    instructions an iteration, against 2,400 in the frame JIT and
    CPython's 3,400. Those calls are charged like any other round trip
    now, and a loop dense in them retires to the frame JIT within one
    poll interval.
  - Locked instructions. `Rc`'s counts are plain loads and stores while
    one thread runs, but `get_mut`, `make_mut`, `try_unwrap` and
    `into_inner` still went through `Arc`'s locked compare-and-swap, and
    a weak handle's clone and drop through its locked increment and
    decrement: about twenty cycles each on this x86, counted as one
    instruction. With the bias held a sole owner now reads its two counts
    and a weak handle updates its count in place (`rc::sole_owner`,
    `Weak`'s `Drop`); `ThinArc::get_mut`, a frame slot's upgrade and a
    traceback's hold on its frame shell do the same. Instance recycling,
    the tuple pool, frame shell recycling, sequence unpacking and the
    deferred-container list each ran one or two per operation: a warm
    call of `mini_interpreter` executed 261,000 locked instructions and
    now executes 900, `sudoku` 196,000 and 400, `tomllib_loads` 207,000
    and 4,700. A loop over `enumerate()` ran two per element (the tuple
    pool's), a seventh of its cycles.
    `target/wt/target/pc-cg/lockcount.py` counts them per function
    (callgrind per instruction, against the binary's disassembly).
  - Loops tier 2 ran worse than the frame JIT. A compiled loop over a
    dict or one of its views took the general iterator step for every key
    (the iterator cloned, a checkpoint, the checked step: 640 instructions
    a key); it takes the core loop's in-place step now, as list, tuple and
    range iterators did, and `for k in d` over ten keys went from 7,900
    instructions a pass to 4,500. An OSR entry and its exit cost about
    4,000 instructions, and the verdict on a loop's entries asked only
    that they average eight iterations: `for x in sorted(xs): pass` over
    ten items ran 7,400 instructions a pass through its entries against
    the frame JIT's 3,400. The minimum now scales with the compiled
    code's size (`osr_min_trips`: 64 iterations for an empty body, eight
    from fifteen statements), so such loops are left to the frame JIT.
  - Tried and reverted: counting a keyword call of a pure leaf against
    its loop (`f(i, c=4)` with a keyword-only parameter runs 1,040
    instructions in tier 2's frameless evaluation against 220 at the
    frame JIT's call site, so a loop of only that call went from 1,040 to
    320). A loop that makes one such call among six other calls still
    runs better in tier 2: the bench gate's `call_overhead` took 15% more
    instructions once the call retired its loop, and 45% more time on
    CI's Linux runner. The frameless evaluation itself is what to make
    cheaper.
  - The frame JIT's `FOR_ITER` helper hands a dict's and a dict view's
    keys and values and a reversed list's items to a step of their own
    (`h_for_iter_view`) instead of the general step: ten of a dict's keys
    3,370 instructions a pass (3,590 before, CPython 1,950), its values
    3,690 (3,920), `reversed(xs)` 3,840 (4,140). Stepped in the first
    helper itself they ran 230 fewer still, but that helper's larger
    frame cost every other loop: a string's 11% more instructions an
    item, `enumerate`'s 3%. The battery caught it after the push.
  - Over the battery's 153 operations the geometric mean of WeavePy's
    instructions over CPython's went from 1.045 to 1.030 on builds
    without PGO (`OrderedDict` iteration 36,000 to 18,600, a tuple
    literal 590 to 460, `list.sort` of ten 4,070 to 3,380, `Color(1)`
    7,000 to 6,150). Most of what these commits fix isn't among its
    cases.
  - A dying tuple whose items other owners keep (`enumerate`'s `(i, x)`,
    a call's `*args`, `zip`'s pairs) gives their counts up in place and
    frees its allocation, instead of going through the trashcan that
    guards deep recursion and the slice's drop glue (about 100
    instructions before its items). An item the tuple is the last owner
    of ends the walk and the nested release takes over, so deep nests and
    finalizers go as before. `(i, i, i)` built and dropped: 540
    instructions to 450 without PGO (CPython 480); `zip` over ten pairs
    11,430 to 10,720.
  - A function's keyword-only defaults are matched to its parameters
    once. A positional call of a function with keyword-only parameters
    asked twice whether its compiled defaults line up with them,
    comparing every name each time (250 instructions a call for five).
    The answer is kept in a byte of the function's padding
    (`PyFunction::kwonly_memo`), reset with its code. `f(i)` of `def f(a,
    *rest, x=1, y=2, z=3, w=4, v=5)`: 1,650 instructions to 1,170 (CPython
    1,240); `Color(1)` on an `Enum`, whose metaclass's `__call__` has
    five: 8,850 to 7,920; `json.dumps` of a small dict 6% fewer.
  - Tried and dropped: a tuple allocated and filled directly instead of
    through `Arc`'s slice constructor (no fewer instructions for a call's
    `*args`), and skipping the tuple pool's clearing walk when its bucket
    is full (35 instructions an element less for `zip`, as many more for
    `enumerate`, which borrows the pool once more).
  - A module that names `__spec__` or `__loader__` in its own code gets
    the pair before its body runs. The lazy pair of the commit before
    (see "A program's own modules import without `importlib`") covered
    attribute reads, but a module that read `__spec__` as a global found
    the `builtins` module's, since a name its dict lacks is looked up
    there next: pydantic's `__init__` builds its lazy imports from
    `__spec__.parent`, and failed to import (CI's ecosystem shards had
    been failing on it and on Pillow's self-test since that commit).
  - Two bugs the new tests found: `list.sort` ignored an unknown keyword,
    and raised `TypeError` for a `list` subclass's instance when called
    with keywords (`super().sort(reverse=True)`).

- **The binary's one-time code leaves the resident set** (this PR).
  Peak RSS on macOS, PGO builds, against CPython 3.14.8.
  - A run executes far more code than it keeps running. Traced on Linux
    with callgrind, `deepcopy` executes 3.2 MB of code in all, on 7.0 MB of
    pages, and one warm call 0.28 MB of it: start-up alone runs 1.5 MB (on
    3.5 MB of pages), and imports and compiles most of the rest. Every such
    page stayed resident. On a PGO build the process had 8.8 MB of the
    binary's code resident after a small workload, against CPython's 4.8
    MB, which was most of the gap in peak RSS.
  - The process now releases its code and constants' pages
    (`crates/weavepy-cli/src/text_trim.rs`): on macOS it maps the binary's
    file over its `__TEXT` segment again, on Linux it advises the image's
    read-only segments away. What the program still runs comes back a soft
    fault a page, about 2.3 microseconds each (5,000 instructions, most of
    them the kernel's), so a release costs two or three milliseconds. A
    traced process is left alone (a debugger's breakpoints are private
    copies of code pages), and `WEAVEPY_TEXT_TRIM=0` turns it off.
  - When to release took two tries. The first rule was a timer: at 10 MB,
    then after waits that doubled from 2 ms. In a 160 ms process that was
    six releases, each in the middle of start-up or an import, where nearly
    all of the 5 MB it dropped came straight back: 3,500 more page faults a
    process, 2,400 of them before the first call. The suite's whole
    processes took 1.5% longer for it, the benchmark modules' imports 28%,
    and a script that only imports 3% to 8% (`import logging` 64.5 ms
    against 60.5).
  - The rule now waits for imports to be over: no module body running and
    none started or finished for a millisecond (the runtime stamps each,
    `weavepy_vm::import_activity`), the resident set within a sixteenth of
    its highest, and 3 MB of file-backed memory gained, over what the last
    release left if imports ran since and otherwise over what had come
    back. Waits that double between releases, from 16 ms, bound a program
    that keeps importing. Most programs release once, a millisecond or two
    after their last import, and a script that only imports never does.
    Whole processes take about 1% longer than with no release, first calls
    1% to 2%, warm calls the same, and peak RSS is 0.87 of theirs (the
    timer's was 0.765, for the costs above).
  - And it waits for the process to be 100 ms old. The rule above fired a
    millisecond after a short script's last import, which is where CI's
    bench gate times its kernels: those of a millisecond or two ran 15%
    longer on Linux (`sumvm` 1.1 to 1.5 ms, `nested_loops` 2.2 to 2.6),
    and on Apple Silicon start-up took a quarter longer (12.9 to 16.1 ms).
    A release is two or three milliseconds for memory a short process is
    about to give back anyway, so the first one now waits until that's a
    fiftieth of the time the process has taken. Over the suite's
    half-second processes the release then takes 4% off peak RSS instead
    of 13% (most of them peak in their first 100 ms); a process that
    lives longer releases as before.
  - Peak RSS came to 1.12 of CPython's before the wait (1.30 with no
    release, and 0.99 with the timer), but RSS counts clean, file-backed
    pages the kernel can drop at no cost. By peak footprint (`/usr/bin/time -l`'s
    figure: private, dirty memory) WeavePy takes 1.29 of CPython's whatever
    the rule, and that's the gap that is left: see "What the measurements
    say".
  - The runtime ticks for it (`set_memory_tick_hook`): when a cycle
    collection comes due, every sixteenth time the eval breaker's countdown
    runs out, and when the JIT's worker goes idle
    (`crates/weavepy-cli/src/memory.rs`).
  - `tools/pgo/order.py` writes the linker's order file for a PGO build
    from its own training run. The checked-in file's names matched 5,291
    of the PGO build's 23,600 functions, and some of the hottest (the
    generic drop of an `Object`) weren't in it. The trainer runs each
    benchmark twice, for three calls and for seven: what the longer run
    executed at least 1,000 times more is what a program keeps running
    (2,523 functions), and comes first, the functions most benchmarks share
    ahead of each benchmark's own. The rest of what the training ran
    follows, start-up's in its first-use order.
  - `tools/pgo/build.sh` builds only the `weavepy` binary: the
    `_testembed` twin was a second fat-LTO link in each of its two builds.
  - A process past 32 MB keeps freed arena ranges resident for 500 ms
    instead of 50: `async_tree` builds and drops about 13 MB a call, which
    was purged and faulted back in every time.
- **Tier 2 analyzes a large body only after work in proportion to its
  length** (this PR). Tier 2 tries code after fifty calls or loop
  iterations, whatever its size, and an analysis costs four to seven
  microseconds an instruction, more when it carves loops out and starts
  over. Over the suite's first calls that's 741 attempts, 140 of which
  compile, and 3.7% of the time; with tier 2 off the first calls take the
  same time in all (1.002: `scimark` 1.51, `tomllib_loads` 1.37 and
  `nqueens` 1.19 against `float_points` 0.90, `regex_mix` 0.91 and
  `chaos` 0.92) and the imports 0.96 of it. The largest single costs were
  bodies it then rejects: `regex_mix` spent 15 of its first call's 64 ms
  on `re`'s compiler (`_parse`'s 1,700 instructions, `_optimize_charset`
  six times over), and `dataclasses._process_class` took 3 ms. A body
  past 256 instructions now needs sixteen calls or iterations for each
  instruction past that, in any phase. `class_creation`'s first call
  retires 13.5% fewer instructions and `regex_mix`'s 6.6%; the other
  workloads and the bench fixtures retire what they did. Asking every
  body for work in proportion to its length (eight an instruction) saved
  more there (20% and 7%) but moved which entries tier 2 compiled and
  when the frame JIT took over elsewhere: `chaos` retired 4% more
  instructions over four calls, `tomllib_loads` and `stdlib_utils` 2% to
  3%.
- **Code a program is done with is released at once, off its thread**
  (this PR). The 100 ms wait above gave back most of what the release
  had bought on short processes, because a full release costs the
  program: the system call, then a fault for every page of code it still
  runs. A profile-ordered binary knows which code that is.
  `tools/pgo/order.py` now puts its hot group (what the training's
  programs keep running: 2,583 functions, 7.8 MB) between two marker
  functions, `weavepy_text_steady_start` and `weavepy_text_steady_end`,
  and the runtime releases only what lies past the second, with the
  constants: what start-up, imports and compiles ran. That needs no
  wait. It happens once, a millisecond after imports go quiet, on a
  short-lived thread of its own (the call takes 0.16 ms there, 0.6 on
  Linux), and the full releases follow by their own rule, counting from
  what this one left. Over the suite it frees about 3.6 MB a process:
  peak RSS is 0.92 of what it is without, and wall time, first calls and
  warm calls are the same to within three parts in a thousand, in two
  interleaved pairs. A binary linked without such an order (a plain
  release build, whose checked-in order file has no markers) has the two
  functions side by side and is left as it was;
  `WEAVEPY_TEXT_TRIM_REST=0` turns it off.
- **A program's own modules import without `importlib`** (this PR). The
  native importer loads a source file itself, but then built the module's
  `__spec__` and `__loader__` before running its body, and building them
  is what imports the machinery: `importlib`, its two bootstrap halves,
  `zipimport` (and `time`), `importlib.util` and `types`. That was 4.9 ms
  on a program's first import of a file of its own, where the import
  itself takes 0.4 (CPython takes 0.3 for all of it: its machinery is part
  of start-up). `-c pass` doesn't show it, and the suite's harness paid
  it in every process. The pair is now built before the body only when
  `importlib.machinery` is already loaded (then it's a call); otherwise
  it's built when something reads `module.__spec__` or
  `module.__loader__`, as the frozen standard library's modules have
  theirs built and as `__main__`'s loader already was. Until then the
  module's `__dict__` holds neither name, where CPython's holds both: a
  program that reads them as dictionary entries without ever importing
  `importlib` (or `inspect`, `pkgutil`, `unittest`, ..., which do) sees
  the difference. A script that imports one module of its own starts in
  0.75 of CPython's time, where it took 0.86 (22.1 ms against 25.4, with
  CPython at 29.7).
- **A busy worker is noticed before a compile's worth is weighed** (this
  PR). The frame JIT keeps one compile in flight, so while the worker
  generates code every other hot function's trigger comes back a
  twentieth of its heat later. Each of those weighed the code first, a
  pass over every instruction: nothing on an idle machine, but where the
  worker gets no core of its own (under valgrind, `go` weighed code
  39,000 times a call, 4% of its instructions) the interpreter's thread
  spent its time deciding again. Two compiles in flight instead of one
  would have code ready sooner (first calls retire 0.3% to 0.9% fewer
  instructions), for 1.2 MB more peak footprint on `go` and 0.4 MB on
  `tomllib_loads`: left at one.
- **f-strings compiled, frameless property setters, and big ints in
  compiled arithmetic** (PR #107). Instructions on Linux.
  - The frame JIT runs `CONVERT_VALUE`, spec-less `FORMAT_VALUE` and
    `BUILD_STRING` itself, through the core loop's own arms. The compiler
    turns `"%s:%s" % (a, b)` into those instructions, as CPython's does,
    and a body holding one had too many exits to compile, so it ran in
    the core loop at every call. `Shape.describe` went from 3,468 to 1,419
    (CPython 3.13: 1,369) and `oo_patterns` 4% fewer. The suite's
    loop-free bodies now have no instruction the native code hands back.
  - A property whose Python setter is the setter shape (`self._x =
    value`) runs it frameless: its one store either happens or doesn't, so
    a decline leaves nothing to undo. `s.width = s.width + 1` went from
    3,173 to 2,081 (CPython 1,379).
  - A product, sum or difference of machine ints that leaves the word,
    and arithmetic on big ints, run the bignum arithmetic in place, in the
    core loop and in compiled code, where they used to leave for the
    general handler (`statistics`' exact ratios: 4.6% fewer).
  - A class whose `__init__` has no store-only shape skips that proof at
    every construction once refuted.
  - Compiled arithmetic takes a `bool` operand as its int value in place
    (`&`, `|` and `^` of two bools stay the core loop's, which keeps them
    a `bool`). It used to leave for the core loop: `getattr(s, "r", 0) +
    hasattr(s, "_w")` went from 1,860 to 1,536.
  - `zlib.compress` keeps its compressor between calls with the same
    level and window, and resets it (`deflateReset`, the same stream a
    fresh one writes) instead of allocating and zeroing a new one's
    tables, which for a short input took more than the compression:
    `bytes_codecs` 4% faster (warm time on macOS; valgrind, which counts
    the zeroing a byte at a time, put it at 15%).
  - A native caller's callback into a compiled function (`map(f, xs)`, a
    sort key) enters the body's native code straight from its lean frame,
    with an activation switch made for it, as a native caller's generator
    step already did, instead of through a burst of the core loop. An
    adapter also skips its pure-leaf attempt, and the item's peek, for a
    callback whose code isn't a leaf. For `map(f, xs)` with an `f` that
    isn't a leaf, that's 3,905 to 3,358 instructions an item (CPython
    3.13: 1,191), and `statistics` 3% fewer.
  - Measured and left: those callbacks still cost 2.8 times CPython's,
    mostly in the adapter's step and the lean frame around the call. Running
    a compiled body with no switch at all stops at its first call, which
    needs one to raise through.
  - A property whose Python setter is one store (`self._w = value`) runs
    in place from compiled code too: where the plain attribute store
    declines, a second helper runs the setter frameless, as the core loop
    already did, instead of leaving the native code for the interpreter.
    A property store costs 1,251 instructions instead of 2,078 (CPython
    3.13: 1,379).
  - A class whose `__init__` takes `*args`, `**kwargs` or keyword-only
    parameters is constructed from compiled code by binding the call
    straight into the `__init__`'s native body, as a plain `__init__`
    already was, instead of through the interpreter's constructor lane.
    `InitVa(i, 2)` with `__init__(self, *args)` costs 2,730 instructions
    instead of 3,582 (CPython 3.13: 1,729); `collections_mix` takes 11%
    fewer instructions (its named tuples' `__new__` lanes) and
    `context_managers` 3% fewer (`suppress(KeyError)`).
  - A regular expression's compiled program is kept on disk beside the
    frozen code (`_sre._cache_get`, keyed by the pattern, its type and its
    flags, invalidated by the regular-expression compiler's sources), so a
    later process skips the pure-Python parser and compiler. A pattern
    that might warn as it parses compiles every time, so its warning still
    shows; a process stores at most 256 and a cache at most 4,096. Imports
    that compile patterns get much cheaper: `decimal` 86 to 69 million
    instructions, `statistics` 112 to 75 million (Linux, CPython 3.13: 46
    and 73 million), and `datetime`, `pathlib`, `statistics` and
    `urllib.parse` together 141 to 102 million. The suite's per-call
    instruction counts leave imports out, so they don't show it.
  - `list(gen)`, `tuple(gen)`, `set(gen)` and `frozenset(gen)` of a fresh
    generator with a simple body, called from compiled code, drain the
    generator's fast steps straight into the new container, skipping the
    constructor lanes between the call and the generator; a set's items
    insert directly while they hash and compare natively. Where the drain
    stops short, what it took goes back in the generator's place (a list,
    or a `chain` of it and the generator) for the ordinary path. Any other
    builtin's collection of a fresh generator (`"".join`, `min`) takes the
    same fast drain first. `set(x for x in ())` costs 3,269 instructions
    instead of 4,141, and `list(genexp)` of eight items 4,606 instead of
    5,497 (CPython 3.13: 2,362 and 4,686).
  - Compiled code runs `RERAISE` itself, as the general loop's arm does
    (the traceback kept, no chaining, a cleanup handler's original raise
    offset back as the frame's line), so an `except` clause that raises
    anew leaves its frame natively instead of through the interpreter. A
    missing attribute that the default lookup certainly misses raises its
    `AttributeError` from the compiled read, without the interpreter's
    resolution passes. A bound method called with a spread tuple or list
    (`f(*args)`, `f = obj.method`) binds its function straight from the
    spread. A caught `AttributeError` costs 3,849 instructions instead of
    6,667 (CPython 3.13: 4,360), the benchmark's `guarded` miss 16,411
    instead of 17,418, and the method spread 1,286 instead of 2,144
    (CPython: 996).
  - `super(C, cls).name` with a class for the receiver (a class method's,
    `__new__`'s, as `fractions` makes its values) resolves in place from
    compiled code, the attribute unbound, cached per site for the
    receiver's version, instead of leaving for the interpreter. An
    operator between two instances of one class calls the forward method
    directly even when the class defines the reflected one too, which
    CPython never tries for operands of one type. A class with a Python
    `__new__` and `object`'s `__init__` is constructed by entering
    `__new__`'s native body directly, and a class called with a spread
    tuple or list (`type(self)(*segments)`) as a `CALL` of the items. A
    generator's body inlines its small callees, as a function's does.
    `Fraction(1, 3) + Fraction(2, 7)` costs 7,625 instructions instead of
    15,591, `Fraction(i)` 4,717 instead of 9,565, and a genexp whose body
    calls a small function 9,672 instead of 10,846 for eight items.
  - A method call of a value an instance holds itself (`self.fn(x)`, a
    function set per instance) remembers the value's position in the
    instance's values under the class's version, instead of resolving the
    name again each time; and `==` or `!=` of two strings in compiled code
    settles without an ordering. `mini_interpreter` takes 1% fewer
    instructions.
  - Measured and left: widening a method site's polymorphic entries from
    three to seven made `mini_interpreter` slightly slower.
  - A class with a Python `__new__` and its own `__init__` (`pathlib`'s
    paths) runs that `__init__` straight from `__new__`'s native return,
    on the call's operands rebuilt, instead of through the core loop's
    continuation; `C(i, 2)` of such a class costs 4,972 instructions
    instead of 5,758.
  - Compiled code runs `WITH_EXCEPT_START` (a `with` block whose body
    raised) as a direct call of the manager's Python `__exit__`, instead
    of leaving for the interpreter at the handler; a bytearray's `+=` of
    bytes extends it in place from compiled code, as the core loop does.
    `with suppress(KeyError): {}[i]` costs 7,286 instructions instead of
    8,416 (CPython 3.13: 5,117), and `bytes_codecs` takes 1.3% fewer.
  - A live frame's `f_lineno` read from compiled code (`logging`'s
    `findCaller` walking its callers) settles in place with the running
    activation's own instruction, instead of through the full attribute
    lookup: `logging_mix` takes 0.2% fewer instructions.
  - A store-only `__init__` may store fresh empty containers too
    (`self.items = []`, `self.index = {}`), so it builds the instance in
    one pass instead of through the leaf evaluator, and a fresh empty list
    is deferred by the cycle collector without its element scan.
    `collections.deque` declares its slots in the order its `__init__`
    sets them, so it lays them out like any slotted class instead of
    keeping a name with each value. `C()` whose `__init__` stores one list
    costs 1,996 instructions instead of 2,602, three stores with a list 2,218 instead of 3,042, `deque()` 3,316
    instead of 4,481 and `contextlib.ExitStack()` 5,630 instead of 6,794.
  - Compiled code reads a field of an instance local in line when its
    site settled on one class (an instance's values laid out over its
    class's, or a laid-out `__slots__` member), and stores over a field's
    scalar in line when the value going in is a scalar or the instance
    is already tracked by the cycle collector, the helpers taking only
    what a guard turns away. Inlined bodies already read fields this way;
    their stores do too now. A store of a function's attribute from a
    local (`wrapper.__wrapped__ = f`, as `functools.wraps` and
    `ExitStack.callback` make it) or a class's no longer leaves for the
    interpreter. `self.x += 1` in a method costs 537 instructions instead
    of 705, `go` takes 5% to 8% fewer, `generators_tree` 3.7% fewer,
    `context_managers` 3% fewer and `mini_interpreter` 1.3% fewer, and
    the closure factory `ExitStack.callback` uses 4,575 instead of 5,968.
    (A store-only `__init__` also records once whether it makes a fresh
    container, instead of asking each call.)
  - A field read of an instance on the stack (`self.board.size`,
    `node.left.value`) is made in line too, the value taking the
    receiver's slot and the receiver's reference going by a plain
    decrement while another owner holds it: `go` takes 1% fewer
    instructions.
  - A constructor's store of a field its class's instances add next
    (the site's `StoreAttrNewKey` shape) appends it in line, after the
    first, when the values have room and the value needs no write
    barrier: `oo_patterns` takes 2.1% fewer instructions, `logging_mix`
    1.7% and `context_managers` 1%.
  - `object.__new__(cls)` in a user `__new__` (`pathlib`'s paths) runs
    from compiled code as the core loop's leaf call makes it, instead of
    registering the activation for the core loop's lane, so the class's
    `__init__` runs natively after it; and a certain attribute miss (an
    unset `__slots__` member that a `try` catches, `pathlib`'s cached
    parse) raises in place even at a site that also calls getters. A
    `pathlib` join and four properties cost 83,347 instructions instead
    of 116,859, and `stdlib_utils` takes 5.7% fewer.
  - An arithmetic site the core loop has seen produce or take a big int
    (`statistics`' exact sums square numerators past a machine word) is
    compiled through the helper that takes every shape, instead of the
    numeric path, which leaves compiled code whenever its result isn't an
    `int` or `float`. Big ints also compare natively (with each other, or
    with a machine int by their sign), and a temporary one that dies in
    the comparison no longer sends it to the core loop. `d[k] += a * a`
    over such values costs 2,109 instructions instead of 2,948, and
    `statistics.mean`, `median` and `pstdev` of 200 floats 3.4% fewer.
  - A scalar builtin of big ints (`math.gcd` of `fractions`' terms) runs
    as a leaf from compiled code, as for machine ints, instead of
    publishing its caller for the core loop's lane: `statistics.mean`,
    `median` and `pstdev` of 200 floats take another 1.4% fewer
    instructions.
  - A site that concatenates sequences or bytes (`buf += packed` of a
    `bytearray`, `a + b` of lists) is noted as a heap value's too, so it
    compiles through the general helper instead of the numeric path that
    leaves compiled code for every non-number: `bytes_codecs`'s packing
    loop costs 4,686 instructions per iteration instead of 5,131.
  - A body too large for one compile runs in chunks, and a raise caught
    by a handler in another chunk (a `with` block's in a loop, whose
    handler is laid out past the loop) now goes on in that chunk, as a
    jump between chunks does, instead of leaving for the core loop:
    `context_managers`'s `bench` left its loop's chunk at every raise,
    twice an iteration, and `context_managers` takes 4% fewer
    instructions. (Weighing the exception edges in where the chunks are
    cut got the same there, but moved `tomllib_loads`'s cuts into a hot
    loop: 1.4% more.)
  - A store through a native property's setter whose fast half runs no
    Python code (asyncio's `Task._log_destroy_pending`, which `gather`
    sets on every child) runs from compiled code, instead of leaving for
    the interpreter: `async_tree` takes 1.9% fewer instructions. The
    setter's full half now takes a value's truth as CPython does,
    running its `__bool__` (it read any instance as true).
  - A builtin called with keywords whose call may run Python code
    (`sorted(xs, key=lambda v: -v)`, `ElementTree.SubElement(parent, tag,
    id=...)`) goes through the core loop's lane for it with the activation
    published, the result in place, instead of leaving compiled code:
    `closures_decorators` and `xml_etree` take 1% fewer instructions.
  - A plain class called with keywords (`C(i, b=2)`, `gather`'s
    `_GatheringFuture(children, loop=loop)`) makes its instance and enters
    its `__init__`'s native code directly from compiled code, the keywords
    bound by the permutation the function call sites use (found for the
    `__init__`, the instance its first positional), instead of leaving at
    the `CALL_KW` and running the `__init__` in the core loop: `C(i, b=2)`
    costs 2,679 instructions instead of 4,531.
  - Open: `test_set` fails about once in a hundred runs, a set missing
    members after a `discard` (`test_discard_absent`, and
    `test_set_membership` after `discard(set(range(3)))`). It predates this
    round, doesn't repeat under the failing run's hash seed, and 480,000
    random discards against a model and runs with collections every few
    allocations found nothing; the dict-map removal (backward-shift
    deletion, then the moved entry re-pointed) reads correct.
  - Next for `exceptions` and `try`-heavy code: a compiled function that
    catches an exception registers its activation for the core loop's
    catch, which needs the activation's frame shell for the traceback
    entry, so the function's return and its caller's then run switched
    (`exceptions` registers `lookup` and `guarded` once per raise).
  - Measured and left: compiling, when its calls make it hot, code whose
    loops have never repeated (`urllib.parse._checknetloc` returns before
    its loop, and stays in the core loop since tier 2 never sees the loop
    run) cut `stdlib_utils` by 1.2%, but `raytrace`'s `Scene.trace` meets
    the test too (its first rays miss the scene and return before the
    light loop), and taking it from tier 2 cost `raytrace` 8.4%.
  - Compiled callees run directly inside their compiled callers' calls up
    to 128 levels deep instead of 48 (the main thread reserves 1 GiB of
    stack and a worker 64 MiB), so a recursion through `lru_cache`
    misses or a solver's search stays native longer before publishing
    its levels for the core loop: `go` takes 0.6% fewer instructions,
    `closures_decorators` and `sudoku` 0.5%.
  - Measured and left: not inlining a recursive call at all, instead of
    once (`go`'s `Square.find` exits its unrolled level whenever the chain
    runs deeper, binding every level for the core loop, 5,779 times a
    call), cost `go` 3% more instructions: the frames the unrolled level
    saves outweigh the exits.
  - Measured and left: tracking an untracked instance through a small
    helper when an in-line store puts a heap value in it (the write
    barrier), instead of leaving the store to the full helper, changed
    nothing measurable.
  - Measured and left: loading a method in line from its site's first
    cache (the class version, then the instance's values checked for the
    name) took `h_method` from 3.3% of `go` to 0.3%, but the compiled
    guards cost as much as the helper's hit had, and `go` took 0.8% more.
  - Measured and left: the hot code footprint is about three times
    CPython's (204 KB of lines run at least once per iteration on
    `context_managers`, against 66 KB), but neither of the obvious
    layout levers moves it. The frame JIT's code for a loop is about 73%
    dense in its hot lines, so moving its cold blocks out would save a
    quarter of the JIT's share at most. About 38% of the hot
    instructions are source lines compiled in more than one function,
    but nearly all of those are reference counts, drops and JIT code,
    which belong in line. Turning the leaf evaluator off changed neither
    instructions nor simulated misses on `class_creation`, `deepcopy`
    or `logging_mix`.
  - Measured and left: compiling code in the frame JIT whose loops tier 2
    has left alone for three hot spells (`pathlib`'s `_parse_path`, whose
    probes keep missing) cut the `pathlib` loop by 4% and enum creation by
    4.5%, but it also took float loops that tier 2 compiles better from
    it: `scimark` took 19% more instructions and `raytrace` 8% more.
  - Measured and left: a builtin that takes keywords and calls back into
    Python (`sorted(xs, key=f)`) through the core loop's call lane from
    compiled code costs more than leaving for the interpreter there.
  - A `BINARY_OP` between two locals that the core loop has run to a
    string (`path += sep + b`) compiles to the helper with its result on
    the stack, instead of expecting a number in line and leaving for the
    interpreter on every other result. `posixpath.join`'s loop of three
    parts costs 4,182 instructions instead of 5,417 (CPython 3.13: 4,016),
    and `path = a; path += sep + b` 1,136 instead of 2,743 (CPython:
    1,478).
  - Fixed: a call from compiled code that spread more arguments than the
    caller's stack had room for, through the core loop's lane, grew the
    stack's buffer under the compiled code, which had loaded its address
    on entry and went on writing to the freed one (`test_pathlib`'s deep
    `glob`, once `posixpath.join` stopped leaving compiled code). Such a
    call now leaves the rest of the activation to the core loop.
  - Measured and left: a `pathlib` path's `base / name` still costs about
    twice CPython's (15,309 instructions against 7,673), spread over the
    calls `__truediv__`, `with_segments`, `__new__` and `__init__` make.
  - Compiled code indexes a list or tuple by an `int` in line, and stores
    into a list over a scalar the same way, where it used to call the
    frameless helpers: the container's tag, an unborrowed list, the index
    in range from either end, the item copied with its count bumped, and
    an owned container's reference given up by a plain decrement (a call's
    result, `self.items[i]`). The core loop serves these subscripts
    without the cache machinery, so a site's cache now settles on the
    shape there while it's still empty, for the compile to read.
    `nqueens` takes 4% fewer instructions, `chaos` 2.7%, `unpack_sequence`
    1.4% and `go` 1.2%. Fixed before it landed: the layout probe read the
    sample vector's capacity as its length when the two were equal, so a
    list with room to spare read past its end from the end.
  - Compiles cost 18% fewer instructions (on `stdlib_utils`'s first call,
    102 million to 84 million): the constant folder skips the
    instructions it can't fold instead of copying each one's operands, the
    simplifier walks the blocks in place instead of copying their
    instruction lists, liveness finds the values that cross blocks and each
    block's upward-exposed uses in one pass with flat per-block lists and
    looks at a block again only when a block it branches to changed, the
    walks over an instruction's uses are in line, a function's integer
    constants are made once (each use rematerializes it), and the register
    state a branch hands its successor reuses a vector. The first call of
    `stdlib_utils` compiles about 35,000 IR instructions, and code
    generation was 15% of it, about 2,500 instructions per IR instruction.
    `class_creation`, which compiles the functions `dataclass` and
    `namedtuple` generate through its warm runs, takes 4.2% fewer
    instructions.
    A second round takes it to 80 million (22% below where it started): the
    simplifier resolves aliases, forwards jumps and counts uses in one pass,
    the folder keeps its operands in a small array and rebuilds each block's
    list in the vector the last one gave up, a call drops what the callee
    clobbers by walking the clobbered registers' bits instead of all 64, a
    parallel move reuses its scratch vectors, and a merge edge lists the
    values live into its block only when it's the first edge in.
  - `exec` and `eval` of a source string reuse the code they compiled from
    the same source under the same compile options (the caller's
    `__future__` flags, the optimization level), up to 256 sources of 16 KB
    or less, unless its parse warned (a warning is emitted at each
    compile). `dataclasses` builds the same `__init__`, `__repr__` and
    `__eq__` source for every class with the same fields, and `namedtuple`
    the same `__new__`, and compiling it cost more than the rest of making
    the class. The cache keeps the encoded form (as the frozen modules'
    cache does), and each run decodes code of its own, bodies on first use:
    reusing the code objects themselves kept what a run's caches and
    compiled code hold (the functions it called) alive with them.
  - Compiled code reads a class attribute through an instance (`self.flag`,
    a class-level default) and a method as a value (`f = self.method`,
    `self._log(msg, args, **kwargs)`, whose `CALL_FUNCTION_EX` takes no
    method load) from the site's own caches, where it used to take the
    core loop's whole resolution at every read: a scalar the site's stamp
    remembers, or the function its method slot resolved at the class's
    version, bound to the receiver, either one only while the instance
    doesn't shadow the name. A scalar's read costs 231 instructions a call
    instead of 511, and `logging`'s `warning(msg, *args, **kwargs)` shape
    3,637 instead of 4,290.
  - `==` and `!=` whose operands are locals or constants, past the
    numbers compared in line, compare two exact strings where they lie
    through a helper that takes no reference: the generic compare site
    copied both operands to the stack and released them after. `tomllib`'s `char == "["` tests take 4.1% of its
    instructions off.
  - Compiled code indexes a pure-ASCII string by an `int` in line as it
    does a list: the byte read where it lies and its single-character
    string taken from the shared table of them, its count bumped, an owned
    string's reference given up by a plain decrement. The core loop
    settles a string site's cache on the shape too. `tomllib`'s
    `char = src[pos]` takes another 1.4% of its instructions off.
  - The collector's registry keeps its entries in chunks of 1,024 that
    never move, instead of one vector that doubled, copying every entry
    into a buffer twice the size while the old one was still there (the
    copy set the peak of a program with many live objects). `async_tree`
    peaks 2.5% to 5% lower and a pending task takes 3,339 bytes instead of
    3,530; instructions are unchanged.
  - A lazily made coroutine's frame (`lazy_coro_bind`'s box) gets an
    operand stack sized to what its code and native code need, as a
    generator's does, instead of room for 16: a suspended coroutine keeps
    it, and a task tree holds thousands. A pending task takes 3,179 bytes
    instead of 3,385, and `async_tree` peaks 5% lower.
  - The linker order file (`crates/weavepy-cli/weavepy.order`) is rebuilt
    from callgrind profiles of start-up and of every pybench workload
    (`scripts/extend-order-file.py`). A third of the functions `go` runs
    had joined the binary since the file was last made, and they sat
    scattered through the text among code no workload touches, so each
    run faulted in pages for a few functions apiece. Peak RSS falls 2.3%
    (the geometric mean of the 33 workloads, every one lower, and
    `sqlite_queries` 7.6%).
  - An instance is a 96-byte allocation instead of 128: its slot storage
    is one tagged word instead of four (a laid-out `__slots__` block now
    holds its layout's owner and values in one allocation, and the per-key
    and packed forms are boxed), and a C extension instance's native body
    pointer lives in a side table behind a one-byte flag. Compiled code
    reads a slot through the word: one more dependent load. Asyncio's
    futures lay their state handle out alone, so finding the state
    compares no names. An instance with no attributes takes 117 bytes
    instead of 149, and one with three takes 182 instead of 214;
    `float_points` peaks 8.4% lower, `oo_patterns` 4.2% and
    `collections_mix` 2.9%. Instructions are within 0.5% except
    `decimal_telco` (1.7% more: a packed decimal's fields sit behind the
    word) and `context_managers` (0.5% fewer).
  - Asyncio's handles and future iterators and `contextvars`' contexts and
    tokens are built with their slots laid out in place, instead of with
    their class's empty slots that the constructor then replaced, and a
    laid-out block takes its values in one copy. `async_tree` runs 1.9%
    fewer instructions.
  - A collector registry entry is 24 bytes instead of 32: it keeps its weak
    handle as the handle's pointer and tag, the tag beside the entry's
    generation and flags, instead of as a `WeakObject`, whose tag took a
    word of its own. Every tracked object costs 8 bytes less (a pending
    asyncio task tracks seven); instructions are unchanged.
  - `async with` over a coroutine `__aenter__` or `__aexit__` runs the
    method's body in line, as an `await` of a coroutine function's call
    does: that path recognized only `GET_AWAITABLE 0`, and `async with`
    marks its two awaits 1 and 2 (the argument only words the error for a
    result that isn't awaitable, which a coroutine never is). An
    uncontended `async with asyncio.Lock()` takes 396 ns instead of 693
    (CPython 351), a trivial async manager 208 ns instead of 504 (CPython
    227), and `async_tree` runs 0.8% fewer instructions.
  - `%(key)s` conversions probe a plain dict with the key's text instead of
    making a `String` and then a string object of it per key (`logging`'s
    `%(asctime)s %(levelname)s ...` record format): `logging_mix` runs 0.2%
    fewer instructions.
  - Compiled code calls an instance's native method (a `deque`'s `append`,
    a future's `done`) directly where its method site cached one: a helper
    checks the class version, the default attribute lookup and that the
    instance holds no attributes of its own, and calls the method on the
    arguments' places, which the code found as it compiled. The fused
    method call it replaces looked the site's tables up twice and decoded
    the argument loads again on every call. A deque `append` and `popleft`
    take 54.5 ns instead of 94.3 (the frame compiler's code alone; CPython
    36.5); `async_tree` runs 2.4% fewer instructions and `graph_search`
    1.9%.
  - Unpacking a tuple only the stack holds moves its items out, instead of
    copying each and then releasing the tuple's own references.
  - Tier 2's hot loops read and store the items of `dict` subclasses that
    keep `dict`'s methods (a `defaultdict`, a `Counter`) directly, as the
    frame compiler's code does, instead of through the general subscript:
    `d[k] += 1` on a `defaultdict` takes 65.5 ns instead of 189.4 (CPython
    68.9).
  - A method load through an instance that found a `staticmethod` or a
    `classmethod` keeps the wrapped function on its site, under the class
    version, and loads it again from there while the instance can't shadow
    the name, instead of running the full method load every time. A site
    learns only from a result shaped as a descriptor's, and remembers a
    version whose attribute isn't one, so polymorphic plain-method sites
    pay nothing. A `classmethod` call through an instance takes 44.9 ns
    instead of 58.5 (CPython 53.5), a `staticmethod` call 24.9 instead of
    45.8 (CPython 46.7), with the frame compiler's code alone.
  - Compiled code reads a frame's or a code object's plain attributes
    (`f_back`, `f_code`, `co_filename`: `logging`'s caller search) ahead of
    the instance caches it would otherwise try first: `logging_mix` runs
    0.4% fewer instructions.
  - Asyncio's `Handle` class lays its slots out in the order its native
    constructor writes them, when `install_handle` finds the class's
    storage undecided (asyncio's classes otherwise keep the per-key form).
    `call_soon`'s handles and `Handle(...)`'s then share one layout, so
    compiled code's guarded slot reads find it: `_run_once`'s
    `handle._cancelled` missed every time. With a deque's laid-out slots
    matched by name identity (the ready queue's `append` and `popleft`)
    and a built-in value's `__class__` read without the instance caches
    (`asyncio.isfuture` of a coroutine), `async_tree` runs 2.3% fewer
    instructions.
  - An attribute site that has read a class's attribute through an
    instance tries that first on its slow paths: `o.k` of a class constant
    takes 38.6 ns instead of 48.3 (container build; CPython about 19).
  - Compiled code reads an atom (a number, a string, `None`) a class holds
    from the attribute site's memo of it while the class and its version
    are the ones it was read under, where the class's metaclass reads
    attributes as `type` does (`ABCMeta` included) and doesn't shadow the
    name. Such reads (`type(self).__doc__` in `contextlib`'s generator
    managers) left compiled code for the interpreter every time.
  - A built-in container's or string's method read as a value
    (`append = y.append`, `memo.get` in `copy.deepcopy`) is bound from the
    site's memo of the method for that kind of receiver (the types never
    change) instead of looked up each time. With the class atoms above,
    `context_managers` runs 2.4% fewer instructions and `deepcopy` 1.4%.
  - The class read remembers a declined name too (an `Enum` member, a
    function), so that `w.kind is not Kind.C` doesn't repeat the
    metaclass and class lookups each time it misses: `comprehensions` ran
    3% more instructions without it.
  - `cls.__new__` of a class that inherits a builtin constructor
    (`object.__new__`, as `copy`'s reconstruction reads it) is read from the
    same memo: 54 ns becomes 29 (container build; CPython 28).
  - Method calls on ints, bools, floats, tuples and bytes take the memoized
    method for their kind as lists and strings do (`x.bit_length()`,
    `f.is_integer()`, `t.count(v)`, `b.decode()`): four such calls take
    249 ns instead of 360.
  - `o.__dict__` of an instance whose class keeps its default managed dict
    returns the dict from the site's memo of that class's answer instead of
    two MRO walks and a type-name test each time: 57.5 ns becomes 31
    (CPython 32), and `deepcopy` runs 0.9% fewer instructions.
  - The `AttributeError` of an attribute certainly missing is built with
    one allocation for its message and the code's interned name for its
    `name` field, and an unset `__slots__` member's class is named from the
    memoized qualified name; whether a name is such a member is memoized
    on the class. `Object::from_str` of a `&str` no longer copies it twice.
    The `pathlib` shape (a property that catches the `AttributeError` of
    its cache slot once per object) runs 5% fewer instructions, and
    `stdlib_utils` and `logging_mix` 0.5% fewer.
  - A keyword call of a function with cell variables (`parse_qs` calling
    `parse_qsl`, whose nested `_unquote` captures its arguments) binds
    through the site's permutation and runs directly: the binders made the
    cells from the bound locals all along, but the specializer refused such
    callees. `stdlib_utils` runs 0.5% fewer instructions.
  - `FOR_ITER` steps a list's or a range's iterator in compiled code
    instead of calling `h_for_iter`, and a store over a local (or a
    `POP_TOP` of a value) that another owner keeps gives up its reference
    by a plain decrement in line instead of calling `h_store`: a loop of
    `x = values[s]` over a list takes 247 instructions an iteration instead
    of 293, `sudoku` 2.2% fewer and `comprehensions` 2.5%.
  - `d[k]` of a dict by a `str` key whose hash is known probes the key's
    home slot in compiled code, the value copied when the slot holds the
    same string or an equal one (a key built apart from the dict's own,
    as `sudoku`'s units are, compared by a small helper), anything else
    through the helper as before: the loop above takes 230 instructions
    an iteration.
  - `len(x)` at a site settled on the builtin `len` reads a list's,
    tuple's or string's length in compiled code (the callee checked by its
    payload word, both references given up by plain decrements) instead of
    calling `h_site_leaf`: `t += len(values[s])` in that loop takes 342
    instructions an iteration instead of 467.
  - Fixed three of the CI bench gate's regressions against `main` (its A/B
    of this branch's tier 2 against Cranelift's):
    - Tier 2's checked `int` arithmetic uses the code generator's overflow
      operations (`add`, `sub` or `imul` and `jo`) instead of computing
      the overflow test from the result: `jitloop` runs 96 million
      instructions instead of 122 (`main` 115), `nested_loops` 73 instead
      of 108 (100), `sumvm` 46 instead of 56 (70).
    - The pin memo tier 2 reuses an object's pin by is 64 entries in sets
      of four instead of 32 in pairs: three of `richards`' eight tasks
      sharing a pair made every miss pin anew, and the table grew by
      reallocation (127 million instructions instead of 164; `main` 131).
    - A constructor's leaf `__init__` runs its plan's native code, as any
      effect leaf's does (its stores buffered, landing at the end), instead
      of always the plan interpreter, when the plan calls something:
      `float_math` runs 718 million instructions instead of 800 (`main`
      706). (A constructor that only computes and stores stays
      interpreted, where its stores land at once: buffering them made
      `mini_interpreter`'s `BinOp.__init__` 2% dearer.)
  - A class's constant read off a class value (`BinaryConstraint.FORWARD`
    in `deltablue`, the receiver on the stack) is answered from the site's
    memo by `h_attr_stack` itself, and the memo fills before the core
    loop's stamp is tried: `deltablue` runs 6% fewer instructions.
  - The in-line release, dict probe and `len` go only where code is likely
    hot: anywhere in a body of up to 160 instructions, else inside a loop.
    Every site's extra code cost `class_creation`, which compiles large
    cold functions (`namedtuple`, `inspect.signature`), 4% more
    instructions; this takes back a third of that.
  - Linux start-up no longer waits out an RCU grace period: the process
    registered for expedited private `membarrier`s when its first VM thread
    started, after the large-stack thread existed, and the kernel registers
    a multi-threaded process by `synchronize_rcu()`. The registration now
    happens at the first bias revocation, the only place the barrier is
    used (a program that never shares cells never registers): `startup.py`
    takes 11.4 ms instead of 32.7 in the container (CPython 11.5), against
    12 ms of CPU either way. CI's bench gate read 13.6 ms against 10.4.
  - `str % dict` whose one conversion is a bare `%r` or `%s` (the dict
    itself is the value: `logger.error("error: %r", {"i": i})`, which
    `LogRecord.getMessage` formats) renders the dict's repr natively when
    its keys and values are plain, instead of leaving compiled code:
    `logging_mix` runs 2.4% fewer instructions.
  - A natively served `datetime`'s, `date`'s or `timedelta`'s public field
    (`current.hour`) is read off its packed state at the start of the
    attribute site's miss path, out of line, instead of after the instance
    probes and the core loop's cached reads: the bench gate's
    `datetime_ops` runs 6% fewer instructions with 14% fewer simulated
    instruction-cache misses, and 8% faster in the container. (CI's Linux
    gate read it 16% to 20% slower than `main`, though fewer instructions
    ran; macOS release builds timed it level.) The next CI run read it
    1.06 on Linux.
  - Cycles, not instructions, are now the gap. `tools/pybench/run.py
    --cycles` counts a warm call's CPU cycles as `--instructions` counts its
    instructions. On a release build (not PGO), on a loaded machine, the
    suite took 1.10 of CPython's cycles against 0.925 of its instructions
    (`exceptions` 1.73, `class_creation` 1.53, `logging_mix` 1.51). The
    simulated cache shows why: a warm call of `nqueens`, `tomllib_loads`,
    `exceptions`, `context_managers`, `deepcopy` or `async_tree` takes 2.5
    to 4.7 times CPython's L1 instruction misses (data misses about 2
    times, branch mispredicts level), spread thinly over a hundred or more
    functions each run about once a call. Compiled code is a fifth of them
    on `nqueens` (`permutations` alone is 16.5 KB). An LLVM inline
    threshold of 100 left the misses within 3% and added 1 to 5% more
    instructions.
  - Compiled code lays out its slow paths after the hot code: a guard's way
    out (`branch_out`), and `BINARY_OP`'s and `COMPARE_OP`'s fallback
    through their helpers, are cold blocks, and the code generator also
    treats as cold any block only cold blocks branch to (a slow path's
    own blocks). `nqueens` takes 5% fewer simulated instruction misses;
    the others moved by under 1%.
  - The code generator is a little cheaper: liveness marks each
    upward-exposed use's value live back along the predecessors to its
    definition, in one pass, instead of iterating a bitset dataflow to a
    fixed point; dropping a value from the live list is O(1); and a
    comparison checks whether its branch follows from its own position
    instead of searching the block. Code generation is 14% of a short
    `deltablue` run's instructions; this takes 1.3% off it.
  - A compiled `d[key]` that misses an exact dict raises its `KeyError`
    from the subscript's own helper instead of re-running the subscript
    through the generic container path first (one dict probe fewer, and
    no `core_container_op`): a caught `KeyError` takes 2,480 instructions
    instead of 2,618 (CPython 1,604). What's left of it is a long tail:
    freeing the exception instance (about 1,000 instructions: its slots,
    `args` tuple and traceback), the unwind and the handler's three
    exception ops, each 50 to 300.
  - Where the warm calls' instructions go, by category, over the suite (a
    container profile of each workload): the core loop's and the frame
    JIT's call machinery about 25%, compiled code 16%, releasing and
    dropping objects 9%, allocation 5%, generators 4% (`generators_tree`
    55%, `coroutines` 48%), the collector's bookkeeping 2% (about 250
    instructions for each list or dict born holding only scalars). Against
    CPython 3.14, a generator's whole life (made, run to one yield, run
    out, freed) takes 2,526 instructions to 1,265, and a `yield from`
    delegation 5,611 to 2,414; a 2-tuple's 432 to 251 and a 1-list's 644
    to 376, while compiled loops, calls and attribute reads take a
    fraction of CPython's.
  - Linux CI's binaries start in about 22 MiB against macOS's 11, the size
    of an unordered build in the container (15.4 ordered, 22.8 unordered).
    `scripts/link-ordered.py` now notes whether it ordered the link, and the
    bench gate's job prints the note: CI's link is ordered (6,136 symbols,
    rustc 1.99.1), so the runner's kernel maps more per fault than the
    container's (larger page-cache folios, likely), not a missing layout.
  - Tier 2 leaves attribute-bound loops to the frame JIT: a loop whose
    attribute reads and writes outnumber its typed arithmetic and compares
    isn't compiled (`WEAVEPY_T2_ATTRS=0` turns the rule off). Each tier-2
    attribute access is a helper call that redoes its guards (about 50
    instructions; `wpjit_attr_get`), where the frame JIT reads or writes
    the field in line, so `attr_access`'s loop took 1,529 instructions an
    iteration in tier 2 against 1,371 in the frame JIT. Calls don't count
    against a loop: a driver loop calling compiled functions (`fannkuch`'s,
    `nbody`'s, `richards`') stays native-to-native in tier 2, which a rule
    that counted them broke (2.1, 1.7 and 1.9 times slower). Over the bench
    gate's fixtures (best of 5 and 8 runs on this Mac): `attr_access` 0.867,
    `deltablue` 0.961, `call_overhead` 0.974, the rest level; the suite's
    instructions are level (`float_points` 0.98). With tier 2 off entirely,
    `deltablue` runs another 7.5% faster: tier 2 compiles 28 of its small
    methods for nothing (13.7 ms) and re-analyzes bodies it can't type for
    each call site (`output` 98 times).
  - Compiled code is 17% smaller on x86-64 (`deepcopy`'s 54.5 KB to 45.2,
    `context_managers`' 78.6 KB to 65.2). Code memory now comes from one
    region reserved within a 32-bit displacement of the binary's own code,
    where the system places it there (`WPCG_FAR=1` declines it): a helper
    call is a 5-byte `call rel32` instead of a 10-byte address load and an
    indirect call, an address in reach (a helper, a global, and on macOS
    most of the heap) a 7-byte `lea`, and a load from a global (the
    release gate a reference count's decrement checks) one RIP-relative
    load. The displacements are written as the code is installed. Branches
    whose targets lie within a signed byte take the 2-byte forms, a
    reference count's increment is one `add qword [mem], 1`, and a compare
    with zero is a `test`. Instructions are level, and simulated L1
    instruction misses moved by under 1% on Linux (the compiled code's own
    by 1% to 8%): the hot code a warm call runs is several times the
    32 KB cache, so the misses track the whole footprint, of which compiled
    code is a seventh. With the class-read memo below, a release build on
    this Mac took 0.986 of `a60298cb`'s cycles over the suite
    (`coroutines` 0.92, `context_managers` and `stdlib_utils` 0.94; single
    workloads move by about 3% between runs) and 0.993 of its
    instructions.
  - A class's function read through a class (`cls.__enter__`,
    `T.method`, as `contextlib.ExitStack.enter_context` and `super`-free
    delegation do) is memoized at its site like the class's constants:
    the site holds the function without owning it, valid while the class's
    attribute version (never reused, and moved by any change to what the
    class's attributes resolve to) stands, so a replaced function still
    dies when the class lets it go. A dunder name `type` doesn't define
    (`__enter__`) is memoized too, and a local class receiver checks the
    memo before the general miss path. The read takes 165 instructions
    instead of 377 (CPython 246), 184 through a global instead of 620
    (CPython 279); an `ExitStack` with two callbacks 2.5% fewer. A name
    `type` itself serves (`__name__`, `__text_signature__`, the getsets
    and members CPython's `type` has) is never memoized, as its data
    descriptor wins over the class's own entry (`test_inspect` caught a
    first version that memoized `__text_signature__`). An instance of the
    class itself that isn't a descriptor (an `Enum` member, `Kind.C`) is
    memoized the same way, borrowed: 184 instructions instead of 695
    (CPython 321), and `x is not Kind.C` 290 instead of 895 (CPython 672).
  - A class attribute read through instances of several classes
    (`self.unit` in a base class's method, as `oo_patterns`' `describe`
    reads it for each kind of shape) took the general lookup on every
    switch of class: the site's class-attribute stamp holds one class.
    Each frame-JIT attribute site now also keeps four classes' values,
    keyed by the instance's class's attribute version and borrowed as the
    class memo's are, for values of built-in types no access binds (a
    string, a number, `None`, an exact container). Over three classes the
    read takes 404 instructions instead of 1,101, over two 383 instead of
    1,747 (with tier 2 off; tier 2's own attribute reads, in a loop it
    compiles, are unchanged). A class whose read the memo can't serve (a
    named tuple's field, a descriptor's value) gets an entry saying so: a
    first version looked the name up again on every such read, and
    `collections_mix` ran 9% more instructions. Over the suite the
    instructions are level (`comprehensions` 0.98, `oo_patterns` 0.99).
  - Tried and dropped: tracking an instance that is about to hold a value
    that could close a cycle (every raised exception, once its traceback
    is stored) by putting it in its young set directly, without
    `track`'s scan of what it holds. A raised and caught custom exception
    took 4% more instructions.
  - `x.__reduce_ex__(proto)` with `object`'s own method, for a plain
    instance whose class keeps `object`'s `__reduce__`, at protocol 2 or
    more (what `copy.deepcopy` calls through its saved bound method), is
    reduced in place from compiled code instead of leaving it for the core
    loop's lane: `deepcopy` 1% fewer instructions. Branch relaxation keys
    its dropped fixups by index instead of hashing their offsets.
  - Tried and dropped: recycling an empty `**kwargs` dictionary from a
    finished call for the next (the pool the pure-leaf path uses): level
    within noise, mimalloc's allocation being cheap; and a four-class
    cache for how instances answer a boolean context (`deque`'s truth in
    `ExitStack.__exit__`'s loop): level, the one-class cache wasn't
    thrashing there.
  - Smaller generators, frames and collector entries. A peak-heap census
    of the worst-memory workloads put suspended coroutines first: in
    `async_tree` they were 36% of the peak heap, about 530 bytes each in
    five allocations against CPython's 220 in one. Three layouts shrink
    without changing what holds what, each to a smaller mimalloc class: a
    `PyGenerator` holds its code as an `Rc<CodeObject>` and its rare
    extras (a set name, an origin, an async generator's finalizer) behind
    one set-once pointer, 64 bytes instead of 80; a frame's operand stack
    keeps its depth and capacity as 32-bit counts, so the boxed `Frame` is
    112 bytes instead of 120 (128 with rounding); and a collector registry
    entry drops its collection-time count and node number, which a
    collection now keeps in arrays of its own, by node (a candidate's node
    is its generation's base plus its position in the list), 16 bytes
    instead of 24, CPython's per-object header. A plain generator takes
    400 bytes instead of 440, and a task parked on a future 1,352 instead
    of 1,534 (CPython 823). Peak RSS falls on all 33 workloads, 1.6% on
    the geometric mean (`chaos` 4.0%, `async_tree` 3.2%, `go` 2.9%), at
    0.998 of the instructions.
  - A future's and a task's callbacks and awaiters are two-word vectors
    (`compact_vec.rs`: a buffer and 32-bit length and capacity), which
    puts their state in the 192-byte allocation class instead of 224: a
    future takes 397 bytes instead of 418, and `async_tree` peaks about 1%
    lower.
  - A function's defaults, keyword defaults and closure are compact
    vectors too, which puts a `PyFunction` (176 bytes) in the 192-byte
    class instead of 224: peak RSS 0.2% to 0.8% lower where many
    functions live (`stdlib_utils`, `logging_mix`).
  - The linker order file is rebuilt from callgrind profiles of start-up
    and of every workload at its full size, twice over (a single short
    run profiles the compiles, not the compiled code's helpers): the 26
    commits since November 6 had added hot functions (`class_poly_hit`,
    `reduce_ex_plain`, the code generator's branch relaxation) that sat
    scattered among cold code. Peak RSS falls about 1.2% across the
    suite, at 0.997 of the cycles.
  - The collector's cache of what a child object is (a candidate, a
    temporary, or neither) is two-way set associative instead of
    direct-mapped. Every suspended generator's frame refers to its module's
    and the builtins' dictionaries; when those two happened to share a
    line, each visit evicted the other and took the registry's hash
    lookup, and a full collection over 20,000 parked generators cost 18.0
    million instructions instead of 12.7, depending only on where the
    dictionaries were allocated. A collection's node numbers (from the
    registry change above) are read without bounds checks, and by a running
    counter in the passes that walk the candidates in order, which takes
    back the 7% that change had added to a collection.
  - A class's `__doc__`, read through a compiled site as a string or
    `None`, is memoized with the class's other attributes (its version
    moves when the docstring is assigned). Counting which attribute sites
    fall through to the general lookup in `context_managers` found one
    site making nearly all of them: `contextmanager`'s
    `type(self).__doc__`, at every construction, which the class memo
    resolved and then declined, as a dunder that isn't a function.
    `type(o).__doc__` takes 31 ns instead of 94 for an `ABCMeta` class
    (CPython 39), and `context_managers` runs 3% fewer instructions.
  - A compiled `x.send(v)` site keeps a generator's or coroutine's `send`
    as its builtin method once it has loaded one (the kind's one unbound
    `send`, with the receiver as its self, as the core loop loads it), so
    later loads skip the general method lookup. Tallying, across the suite,
    which method sites fall through to that lookup put `coroutines`'
    `avg.send(i)` and `coro.send(None)` first. `g.send(i)` takes 77 ns
    instead of 90 (CPython 125), and `coroutines` runs 3% fewer
    instructions. (The same tally's polymorphic `node.eval(env)` sites in
    `mini_interpreter` see six classes against four entries, but five
    polymorphic entries instead of three changed its instructions by
    0.015%: those loads are served cheaply further down the same path.)
  - A builtin type's call from compiled code (`int(text)`, `float(text)`,
    `range(n)`, `ValueError(m)`) that the site was compiled without
    knowing (a loop that grew hot in its first call compiles before the
    core loop notes the type) is constructed in place by the constructor
    helper, as the type site's helper does, and noted then; it went through
    the general call's layers (a loop of five `int(text)` calls took 5,008
    instructions a pass, now 3,653). `int` and `float` parsing no longer copy their text when
    nothing in it needs normalizing (ASCII without underscores) and check
    the `inf`/`nan` spellings only when a letter is present. `float(text)`
    takes 92 ns instead of 150 (CPython 85), a failed `int(text)` caught
    as `ValueError` 2% fewer instructions in `exceptions`.
  - A small function whose loop tier 2 compiles (`def f(): return [x * 2
    for x in t]`), called from a frame-compiled loop, took three times
    CPython's time (739 ns against 240). Its activations ran tier 2's code
    from the lean call path, where the frame JIT never counted them, so the
    inliner judged `f` "not warm" and the caller left for the core loop at
    every call (the core loop's step, the full `CALL` handler, then tier
    2's entry: about 2,600 of the call's 7,800 instructions). The inliner
    now counts a callee tier 2 compiled as warm, and the core loop notes
    such a callee in the call site's shapes when it declines an inline
    activation for it (a function made anew at each call of its caller was
    otherwise never known to the site, since every call after the first
    few ran tier 2's code). The caller takes `f` in line as it does without
    tier 2: 3,414 instructions a call instead of 7,774 (CPython 3,494), and
    7,761 to 3,362 for a nested `f`; 286 ns instead of 724 (CPython 235),
    and a lambda's the same (753 to 290 ns). A callee's tier 2 code still runs when
    the interpreter or tier 2 calls it, and a body too long to inline keeps
    it too.
  - Tier 2's step of a list or tuple iterator into a scalar lane (its
    commonest opaque loop) runs in a small function of its own, reading the
    iterator and the list through guard-free views, with the rest of the
    general step behind it: about 100 instructions an element became about
    50, mostly the register saves of the large function and an out-of-line
    `pack`. A comprehension over a tuple in a loop tier 2 compiles takes
    3,476 instructions a pass instead of 4,086 (CPython 3,287), 286 ns
    instead of 324 (CPython 228). The suite's
    instructions are level with both changes (geomean 1.000).
  - Tried first and kept as findings: with tier 2 off the suite runs 4.4%
    more instructions (`scimark` 1.71, `tomllib_loads` 1.49, `logging_mix`
    1.20, `async_tree` 1.15, `nqueens` 1.11, the rest within 4%); with tier
    2 declining loops that aren't over a `range`, `f` took 307 ns but
    `raytrace` 15% more time; declining only short bodies left the suite
    level. Calling tier 2's code in place from the core loop (skipping the
    full handler) would need the lean callers flushed first, since the
    callee can run any Python, so the inline path is the cheaper fix. Two
    builds of the same source can differ by 2 to 3% in `async_tree`'s
    instructions (1.02 with tier 2 off, where the change can't act).
  - An `Rc`'s release of its last reference runs out of line
    (`Rc::drop_last`); only the shared release (a decrement that leaves the
    object alive) stays in line at every drop. `Object`'s destructor and
    every function that drops a counted reference took the finalizer test,
    the nested release and the free in line, once per variant: the binary's
    text is 172 KB smaller, and the suite runs 0.3% fewer instructions
    (none more). Simulated instruction-cache misses moved within layout
    noise (`async_tree` 1% fewer, `context_managers` and `exceptions` 2%
    more).
  - Where `async_tree`'s and `context_managers`' time goes, with
    instructions near CPython's: cachegrind on release builds counts four
    times CPython's instruction-cache misses (`async_tree` 33.5 million a
    warm call against CPython 3.13's 8.1, `context_managers` 69 against
    20), and twelve times its last-level misses in `async_tree`. A fifth of
    them are in compiled code (an 8% miss rate), the rest spread thinly
    over hundreds of functions (an event-loop step runs the loop's handle,
    the context, the task's step, the generator's resume, compiled code and
    `call_soon` in turn). A parked task takes 1,238 bytes against 811: its
    context copy alone is two allocations (96 and 56 bytes) where
    CPython's shares one immutable mapping.
  - The frame JIT generates machine code on a worker thread. A compile's
    lowering reads the code's caches and the objects they hold, so it stays
    on the interpreter's thread, but its functions are plain data: the
    worker generates their machine code (about two-thirds of a compile's
    time) while the code goes on running as it was, and the code's next
    activation or back edge installs and publishes it. At most one job is
    in flight (a compile that gets hot while the worker is busy waits for
    its heat's next trigger), the worker hands its allocator pages back
    whenever it runs out of work, and installing stays with the
    interpreter's thread, so the worker holds no lock of the VM's; a forked
    child drops the compiles its parent's worker had (a fork handler bumps
    a generation) and compiles them again, and `os.fork()`'s many-threads
    warning doesn't count the worker. Against generating in line, the same
    binary's first calls take 0.972 of the time (`stdlib_utils` 0.90,
    `chaos` 0.90, `scimark` 0.91, `raytrace` 0.92, `class_creation` 0.92),
    warm instructions are identical, and peak memory is 1.4% higher
    (`raytrace` 8%, `chaos` 5%): the worker's scratch and the
    interpreter's allocations are now alive at once. Two jobs in flight
    cost 2.5% and an unbounded queue held each waiting compile's functions
    (40 compiles at once held 2.4 MB). `WEAVEPY_FRAME_JIT_SYNC=1`
    generates in line.
  - Tier 2's definite-assignment analyses (a region's live-in slots, and
    what interpreted code leaves an OSR root to read) run their fixpoints
    over bit sets, each block's stores collected once, instead of cloning
    and intersecting hash sets on every pass. In `class_creation`'s first
    call tier 2's analysis was 9% of all instructions (it analyzes the
    fresh methods `dataclasses` builds), the two fixpoints 18M of them; the
    whole first run now takes 1.8% fewer instructions (`comprehensions`
    0.6%, the rest level).
  - Tried and dropped: one out-of-line copy of the quiet loop
    (`quiet_run_from`), which `#[inline(always)]` copies into its four
    callers (about 25 KB each: calls, generator steps on both sides of the
    stack-growth check, and native callers' callbacks). The text shrank 82
    KB, but simulated instruction-cache misses fell only 1% to 2% and the
    warm time rose 0.8% (`context_managers` 9.7%, `async_tree` 3.9% less):
    the copies are rarely in the cache together, and each caller's copy
    folds its constant arguments.
  - Cachegrind of a build that generates code on a worker thread needs
    `WEAVEPY_FRAME_JIT_SYNC=1`: valgrind runs one thread at a time, so the
    worker's compiles land far later and `async_tree`'s warm call counted
    817 million instructions instead of 566.
  - Where the asyncio and generator gap is, and what would close it: on
    the PGO build a `sleep(0)` round trip runs 1.10 of CPython's
    instructions but 1.58 of its time, and cachegrind counts 4.5 times
    CPython's instruction-cache misses (about 83 KB of code touched a step
    against 18.5 KB). CPython runs a coroutine's whole send chain in one
    eval loop; here a step passes through some thirty helpers (the task
    step, `generator_send_lean`, `lazy_await`, `lazy_gen_resume`,
    `core_gen_make`, `gen_native_yield`, `retire_gen_frame`, ...), each
    building its own state: a resume from compiled code builds and drops a
    30-field native `State` and a resume record, and a trivial generator's
    life costs 2,380 instructions (creation about 790 over a dozen helpers,
    each resume about 470, the end about 340) against CPython's 1,210. No
    one piece is large: the lever is a lighter resume protocol, a compiled
    consumer entering a parked generator's compiled body directly (as
    `FOR_ITER_GEN` pushes a frame) with the generator's state kept in a
    form the native code reloads cheaply. Smaller findings: `findCaller`
    runs 1.41 of CPython's instructions (frame materialization, about
    1,900 a call), and `ExitStack` 1.47 and `suppress` 1.21 (constructor
    and `*args` binding, closure creation, spread thinly).
  - Which generator paths the workloads take, per warm call (callgrind
    call counts): the frame JIT's lazy resume carries nearly all of them
    (`generators_tree` 640,000 resumes, 295,000 of them a collapsed `yield
    from` chain's; `sudoku` 130,000; `nqueens` 40,000; `async_tree` 15,500
    by fast step, 15,500 lazily and 18,700 through the task step's
    `generator_send_lean`), and in `sudoku` and `nqueens` every
    `h_for_iter_gen` first tries a fast step that declines. Resumes aren't
    where the generator gap is: summing a depth-15 tree through recursive
    `yield from` costs 2,901 instructions an item against CPython's 3,123
    (a collapsed chain resumes its innermost generator in constant time,
    where CPython's sends pass every level), and a flat generator 864
    against 1,045. What costs is each generator's life outside its body:
    creation about 870 instructions over a dozen helpers, the end about
    230, the object's free about 170, against CPython's few hundred in all.
    Forcing the creation helpers in line changed that by -1% to +3%, so
    function boundaries aren't the cost either: the work is spread over
    the pools (the generator object, the frame box, the locals and the
    stack each kept apart), the reference counts a frame takes and drops
    (code, globals, builtins, cells), and the collector's bookkeeping
    (about 150). Pooling a finished generator's frame per code object, with
    its references kept, would leak: the pooled frame holds the module's
    globals, which lead back to the function and its code, so code made at
    run time (`dataclasses`' methods) would never be freed, and breaking
    that loop gives back most of the saving.
  - A task's context costs nothing until something uses it. A task keeps a
    copy of its creator's context, which CPython makes as one small object
    over a shared immutable mapping; here a `Context` is an instance and a
    block of slots (152 bytes, two allocations), made for every task and
    entered and left on every step. A task now keeps the copied mapping
    itself, and its steps run over it as an unnamed current context
    (`contextvars_native::run_in_snapshot`). The `Context` is built only
    when Python code can see it (a `ContextVar.set` or `reset`, the task's
    `get_context()`, a handle's `get_context()`, a context-switch watcher,
    a loop whose `call_soon` is Python code), and the task keeps the one
    built during a step; a step scheduled before it was built runs in it
    too. A future's done callbacks scheduled natively keep their copied
    mapping the same way. `ContextVar.get` and `decimal`'s context lookup
    read the mapping directly. Over a tree of 7,776 sleeping tasks each
    parked leaf takes 2,420 bytes instead of 2,745 (CPython 1,530), and
    the tree runs in 0.89 of the time; in the suite `async_tree` takes
    0.93 of the previous build's time and its peak memory ratio falls from
    1.47 to 1.39, the rest level (geomean 0.990). The rest of a parked
    task is its three coroutines (`leaf`, `sleep` and `__sleep0`, about
    1,090 bytes over nine allocations; a lazily awaited coroutine that
    suspends keeps its activation's box and a stack sized for compiled
    code), its state (184 bytes reached through a handle slot and a
    registry), and the loop's `Handle` (216 bytes) and step callable.
  - `f(*args, **kwargs)` of a native method bound to its receiver runs
    from compiled code. A wrapper forwarding to a saved `log.append` took
    1,132 ns a call against CPython's 159: a spread call of a bound native
    method found no in-place path. A bound leaf method now runs in place,
    its receiver first as a `CALL` passes it: 291 ns. A non-leaf method
    (`ExitStack.callback(log.clear)`) still takes the core loop's lane,
    494 ns against 119. The suite's instructions are level: no workload
    forwards to a native method in its loop. (Sending a forwarding wrapper's
    non-leaf native callee through `CALL_FUNCTION_EX`'s lane too, instead
    of leaving compiled code at its `BUILD_MAP`, broke `test_io`'s
    interrupted-write test, whose `write` then finished before the alarm,
    and was taken back out.)
  - A blocking native call (`select`, `time.sleep`, a lock) puts the
    thread's lazily running activations on the spine first only when
    something could read its frames while it blocks: another thread
    (which turns shared reference counts on before it starts, as
    faulthandler's watchdog does) or a faulthandler dump armed for a
    signal. An event loop's `select` blocks once a step, and its pending
    callers (`KqueueSelector.select`, `BaseEventLoop._run_once`)
    registered each time: a `sleep(0)` step runs 39,700 instructions
    instead of 41,500 (CPython 33,400, most of it the system call on both).
  - Where the rest of a step goes: a `sleep(0)` round trip, the loop's
    iteration included, runs 24,300 instructions over 1,916 distinct cache
    lines of code (120 KB, four times the L1 instruction cache) in 232
    functions, none above 96 lines. The direct call `_run_once` makes to
    `handle._run()` still registers once a step (the lazily awaited
    `sleep`'s coroutine suspends), and a few compiled sites take their slow
    helper every step (`h_method`'s `method_slow`, `attr_stack_slow`, an
    instance's truth).
  - A class's scalar attribute read through an instance (`self.LIMIT`)
    runs in compiled code. It took 238 instructions a read against
    CPython's 63: compiled code called the attribute helper, which missed
    its field cache, called its slow half, and found the class's value in
    the site's memo after proving by a name lookup that the instance
    doesn't shadow it. The site now remembers what proves that without a
    lookup (the class's shared names and how many precede the attribute's,
    as a leaf method site does), and a site the interpreter has seen read
    a class's scalar through an instance checks its first memo entry in
    line: the class's version, no published `__dict__`, values unborrowed
    and laid over the proved names, then the value's copy. 111
    instructions (a field's read takes 99). The suite is level.
  - A positional call of a function with keyword-only parameters, all
    defaulted (`def f(a, *, key=None)`), lowers in line like any other:
    the inliner refused every callee with extended parameters, so such a
    call took the frameless-leaf evaluator, matching each keyword-only
    default to its parameter by name on every call. The plan now binds them
    with the positional defaults in one helper (a rebound
    `__kwdefaults__` declines it), and the defaults, which the compiler
    lists in the parameters' order, are taken in that order when the names
    line up. A call of `def f(a, b=2, *, c=3): return a` takes 352
    instructions instead of 927 (CPython about 595), one whose body calls
    `len` 598 instead of 1,391 (about 905). A keyword-only parameter given
    by keyword still takes the evaluator: 1,026 against about 550.
  - `functools.reduce` reads a tuple's items, or a list's by index, without
    an iterator, and calls a native function's leaf half (`operator.add`)
    before the general call: ten additions take 8,457 instructions instead
    of 11,673. CPython's take 3,632, and each element still costs about
    400 here.
  - A subscript site that has run an instance's Python `__getitem__`
    calls it first from compiled code. The method was the last resort:
    compiled code tried the native containers' helpers in turn (six of
    them, each checking and declining) before the direct call. `o[1]` takes
    439 instructions instead of 727 (CPython about 258), and a
    `__getitem__` that indexes its own list 789 instead of 1,097 (about
    359).
  - Calling a native function that isn't a leaf from compiled code asked
    the leaf registry about it seven times over (two hash lookups each)
    and matched its name against the core loop's list of about 150 lane
    names twice, failing every comparison for a name the list doesn't
    hold. The registry's last miss is memoized (by address and registry
    generation), and the lane verdict by the name's address, as
    `builtin_needs_interp`'s is; `operator`'s leaf halves add or
    multiply two small ints or floats without the general operation's
    promotions. Calling `functools.reduce` over a pair takes 4,070
    instructions instead of 5,170, and ten additions through it 5,392
    instead of 8,457 (CPython 3,632). Calling such a function still costs
    about 3,000 instructions over CPython's: `vars(o)` takes 4,695 against
    915.
  - On a PGO build at `8ebbbdeb` (November 10, 2026): 1.000 of the
    `57960cea` build's warm time (`stdlib_utils` 0.94 to 0.96,
    `class_creation`, `deepcopy` and `async_tree` 0.95; `generators_tree`
    and `float_points` 1.07, traced to the cache-table change tried and
    dropped below) and 0.991 of its peak memory. CPython's own numbers moved
    between the two sessions (its peak memory 0.84 of the earlier
    session's, its times up to 1.15 of them), so this run's ratios to it
    (warm 0.789, cold 0.884, peak memory 1.497) aren't comparable with the
    earlier checkpoint's.
  - On a PGO build at `57960cea` (November 10, 2026): warm time 0.873 of
    CPython's, cold 0.980 (from 1.007), peak memory 1.266 (1.253 the
    previous session; CPython's own moves between sessions), and 0.991 of
    the previous PGO build's time. `async_tree` takes 1.27 of CPython's
    time (from 1.45, 0.92 of the previous build). The worst warm times are
    `async_tree` 1.27, `logging_mix` 1.15, `context_managers` 1.14,
    `deepcopy` 1.12 (its instructions unchanged; its time moved 2 to 5%
    between runs), `closures_decorators` 1.08 and `collections_mix` 1.07.
  - Fixed: a signal that a native function trips (`os.kill` of this
    process) now runs its handler as the call returns when the core loop's
    lane runs the function, as CPython's calls of C functions check the
    eval breaker, with the activation's frame for the handler; it ran at
    the next instruction boundary the general loop reached. And
    `str.format`'s native body, which direct calls and compiled code use,
    now raises CPython's errors for an empty attribute (`'{0.}'`), for
    switching between automatic and manual numbering (`'{}{1}'`), and for
    a format spec nested twice, looks up attributes through the
    interpreter (`'{0.real}'`), and reruns any template it rejects through
    the interpreter's formatter for the exact error; only a spread call
    (`f(*args)`) reached that formatter before.
  - Tried and dropped: letting every native function whose body is the
    whole call (`native_call_ic_safe`) take the core loop's lane from
    compiled code instead of the allowlist of about 150 names. Calling
    `functools.reduce` over a pair took 1,295 instructions instead of
    4,070 (CPython 1,122), but `test_unittest`'s
    `testAssertRaisesRefcount` found two references to the function
    `assertRaises` called left behind after the class's earlier tests
    had warmed the paths (some native among them keeps the frames alive
    that `traceback.clear_frames` should clear).
  - A keyword call of a native function or method costs about 3,000
    instructions over CPython's: `xs.sort(key=None)` takes 3,770 against
    880, `s.split(maxsplit=1)` 4,016 against 1,488, `int("ff", base=16)`
    3,957 against 1,989. Compiled code leaves for the full handler there,
    but sending those calls through the core loop's lane instead (its
    general call takes keywords) saved only `sort`'s exit (3,361): the
    cost is the general keyword call itself (the `String` per keyword, the
    dispatch by name), which is the next thing to make cheaper there.
    Fixed on the way: `str.split` and `str.rsplit` ignored a keyword they
    don't take (`'a'.split(bogus=1)`).
  - Tried and dropped: `LOAD_GLOBAL`'s cache hit checked in compiled code
    instead of in `h_global` (1.1% of the suite's instructions, averaged
    over the workloads): the suite came out level (1.001), `raytrace`
    1% lower and `class_creation` 3% higher, its fresh code compiling the
    longer sequence at every global load.
  - Where the suite's instructions go, by function, averaged over the 33
    workloads' warm calls (callgrind): nothing takes more than 1.3%
    (`Object`'s drop glue, `mi_free`, the allocation, `h_call_site`,
    `h_site_leaf`, `h_global`, `core_store_init`), and the first fifty
    together take about 30%.
  - A spread call of a builtin, or of a native method bound to its
    receiver, from compiled code (`callback(*args, **kwds)` of a saved
    `log.clear`, as `ExitStack.callback` wraps it) spreads the items over
    the call's operands and runs as a `CALL` of them would: a leaf half in
    place, any other body the core loop's lane takes through that body.
    Only a leaf builtin's spread ran on the frame, collecting the items
    and the operands into two vectors; the rest left for the core loop's
    general call. `cb(*a)` of a bound `list.clear` takes 931 instructions
    instead of 2,394 (CPython 172), `cb(*a, **k)` with an empty `k` 924
    instead of 5,098 (779), `len(*a)` 617 instead of 1,232 (491), and an
    `ExitStack` with a callback 24,432 instead of 27,026 (16,391). Fixed
    on the way: builtins that take no keywords (`abs`, `len`, `divmod`,
    `hash` and others) ignored any they were given; they now raise
    CPython's `TypeError`.
  - Less memory per code object that runs: the per-site side tables of
    code that never warms (most of it) cost a word each instead of four,
    and three rarely built values (a generator's names, `co_name` and its
    neighbors as objects, `co_positions()`) a word instead of up to seven.
    The heap after `import logging` holds 6.4 MB more than at start-up
    (sampled): about 3 MB of it for the code that ran (its decoded bodies,
    constants, names, caches and tables), 1 MB for classes and 0.5 MB for
    functions.
  - Tried and dropped: allocating the inline cache table (16 bytes an
    instruction) only once the code runs an instruction again, dropping
    the writes of code that runs once from top to bottom. With the boxed
    tables above it cut peak memory after `import logging, io` by 248 KB
    (of 17,232; CPython 13,316), but blocks that ran once before a compile
    then looked as if they never ran (their sites unresolved), so the frame
    JIT compiled them as exits: `generators_tree` retired 5% more
    instructions and `float_points` 3%.
  - A keyword call lowers in line when its keywords aren't the callee's
    next parameters in order: a keyword past a defaulted parameter
    (`f(a, c=3)`), keywords in another order, or a keyword-only parameter
    given by keyword. The plan maps each argument to its parameter, and one
    helper fills the rest from the defaults before any argument is
    written (a rebound `__defaults__` or `__kwdefaults__` declines it). Only
    keywords that continued the positional ones lowered in line before;
    the rest took the frameless-leaf evaluator or a direct call. `f("ab",
    c=3)` of `def f(a, b=1, c=2): return len(a)` takes 477 instructions
    instead of 1,314 (CPython 841).
  - Where `stdlib_utils`' time goes: `pathlib` and `urllib.parse` take
    about 1.9 times CPython's time on their own (1.25 to 1.35 times its
    instructions), and `datetime`, native here, a tenth of it. A
    `urllib.parse` keyword call of a long function (`parse_qsl(...,
    _stacklevel=2)`) costs about 700 instructions in the direct call's
    binding; in `pathlib` much of the work runs in the core loop, its
    short comprehension loops left to tier 2 (item 12 below).
  - A function whose loops run a few iterations a call and call no Python
    function or method natively (a filtered comprehension over a short
    split, `pathlib`'s `_parse_path`) gets a frame-JIT body, and compiled
    callers call it directly, though tier 2 compiled it. Tier 2's compile
    now records the iterations a call it measured for such code; at 16 or
    fewer, a compiled caller's direct call that finds no body compiles one,
    and the direct call no longer declines that callee (tier 2 keeps the
    interpreter's calls and its own). Each such call went out to the core
    loop and into tier 2's framed entry, which costs several thousand
    instructions. `[x for x in s.split("/") if x]` as a function takes
    4,735 instructions a call instead of 7,041 (CPython about 4,400), and
    `PurePosixPath(...).parts` of a new path 37,925 instead of 41,991;
    `stdlib_utils` retires 2% fewer instructions, and the rest of the suite
    is level. A loop that calls Python code stays with tier 2, which runs
    its calls better: with it, `raytrace` (whose `first_hit` loops over
    four objects calling a method) retired 9% more instructions. (A first
    version also counted loop-free code as short and compiled
    `with_segments`, which takes `*args`, for one local too many, so its
    every call found no body: `p / "x"` took 42% longer.)
  - Reading a protocol dunder or a native method off a class is memoized
    at the site: `dict.__setitem__`, an inherited `D.__setitem__` and
    `type(self).__setitem__` (as `OrderedDict.update` checks at every call),
    `list.append` read for a call. The class-attribute fast paths admitted
    only a short list of dunders, though `type` defines none of the
    container, iteration, comparison and arithmetic ones as a data
    descriptor, and kept a native method found on the class only for
    `__new__`. `dict.__setitem__` takes 187 instructions instead of 2,283
    (CPython 301), `OrderedDict()` 5,473 instead of 7,519 (CPython's is C:
    1,162), and `list.append(lst, x)` 1,663 instead of 1,932 (756): calling
    a native method unbound still takes the core loop's lane.
  - Construction costs left: `object()` takes 2,194 instructions against
    848, `defaultdict(list)` 5,073 against 1,989 (the general type call, a
    native `__init__` reached through a bound method), and `deque()` 4,018
    against 1,910 (its `__init__` is Python, over four slots).
  - `super().__init__()` or `dict.__init__(self, ...)` in a `dict`
    subclass's `__init__` runs `dict.__init__`'s body in the core loop's
    lane (it reads the receiver's payload itself), and a compiled call of
    a builtin the lane runs (`object.__setattr__(self, name, value)`) runs
    its body as the settled-builtin helper does, leaving a lazily running
    caller lazy. `dict.__init__` on a dict payload went to the full call,
    and the compiled call registered its caller first. Constructing a
    `dict` subclass whose `__init__` calls `super().__init__()` takes 3,247
    instructions instead of 7,667 (CPython 3,107), one calling
    `dict.__init__(self)` 3,350 instead of 7,475 (2,664), and a
    `__slots__` class setting two fields through `object.__setattr__`
    5,104 instead of 5,602 (3,859).
  - Three everyday operations off the slow path, found by a sweep of 57
    common operations against CPython: `getattr(point, "x")` of a named
    tuple reads the field through its tuplegetter (1,957 instructions to
    724; CPython 546), `dict.setdefault` with a `str` or `int` key is a
    leaf half that probes once (1,577 to 1,105; 784; an unused default
    that could finalize, `d.setdefault(k, Noisy())`, keeps the full path,
    which runs its `__del__` before the next statement), and a
    `for i, x in enumerate(xs)` loop over a list, tuple or range retires
    its iterator at the end in compiled code instead of leaving for the
    core loop (a five-item loop 4,369 to 2,741; 2,594). `comprehensions`
    retires 5% fewer instructions. Still behind in the sweep:
    `functools.partial(f, 1)` construction (3.0 times CPython's
    instructions: a native class's general construction, its slots set by
    name), `struct.pack` (2.7), a small `json.loads` (1.9),
    `io.StringIO(...).read()` (1.8), `A & B` of small sets (1.5), and
    `list(enumerate(xs))` and `zip` loops (1.4 to 1.6).
  - `json.loads` and `json.dumps` called from compiled code run the native
    scanner and encoder in the core loop's lane: a decoder's `scan_once`
    and an encoder's `_iterencode` are builtins the lane didn't know, so
    every call left compiled code, registering the lazily running
    `loads`, `decode` and `raw_decode` on the way. `json.loads` of a
    one-key document takes 14,961 instructions instead of 21,544 (CPython
    12,153), of a three-key one 18,053 instead of 25,114 (16,451), and a
    small `json.dumps` 27,841 instead of 30,236 (23,233).
  - Calls from native code into Python code, measured again: a plain
    function or a pure leaf is at parity (`map(f, xs)`), but a method that
    changes state (`map(obj.step, xs)`) costs about 2,800 instructions a
    call against CPython's 1,300, most of it tier 2's native entry
    (`try_call_native_direct`: about 550 of its own, the pooled argument
    buffers, guards and a dozen reference-counted clones into its context).
    Iterating an instance with a Python `__next__` costs 32,882
    instructions for five items against 10,255, and a dict lookup keyed by
    a frozen dataclass instance 15,281 against 3,351.
  - Why caught exceptions cost more inside a function another compiled
    one calls: catching runs the handler search with the activation on the
    switch (`h_catch` settles it), so a direct call whose body catches an
    exception registers, and so does every lazily running caller above it.
    In `exceptions` the `lookup` and `guarded` calls register 119,000
    times a warm call. Raising out of a callee and catching in the caller
    runs 6,700 instructions against CPython's 3,650, of which the crossing
    costs 3,090 against 1,270. A traceback entry refers to its
    activation's shell, which a direct call doesn't have; catching without
    registering needs entries that name the record and are made whole only
    if they outlive the call (on its return or raise), so a clean return
    checks for them.
  - A dict probe keyed by an instance whose `__hash__` and `__eq__` are
    small Python functions (a frozen dataclass) settles in the leaf
    evaluator when the stored key is an equal instance of the same class,
    not only the same one: its `__eq__` runs as a pure leaf in the table
    walk. Before, the probe hashed the key up to three times (compiled
    code's quick probe, the subscript's, then the full probe's) and ran
    `__eq__` through the full comparison. A compiled leaf plan reads
    `obj.__class__` of a plain instance directly instead of through the
    general attribute read, whose field cache never holds it (the
    dataclass `__eq__` compares `other.__class__ is self.__class__`).
    Warm, `d[K(1, "a")]` takes 4,144 instructions instead of 12,085
    (CPython 3,139), and `k == other` 1,831 instead of 3,571 (1,795).
    `hash(obj)` of an instance hashed by identity is a leaf half (2,624 to
    370; CPython 429).
  - `operator.attrgetter("x")` called on an instance reads the attribute
    as `getattr`'s leaf half does, and an adapter's callback or a
    `sorted` key that's an `attrgetter` or `itemgetter`, or a pure-leaf
    function, runs in place. `sorted(xs, key=attrgetter("x"))` over 100
    instances takes 143,000 instructions instead of 251,000 (CPython
    75,000), and `sum(map(attrgetter("x"), xs))` 135,000 instead of
    313,000 (46,000). Calling the getter from compiled code still costs
    3,600 a call against 790, most of it tier 2's native entry.
  - A loop tier 2 didn't take no longer stays interpreted. The frame JIT
    leaves code whose loops tier 2 may still take to it, and tier 2 stops
    asking only once every loop header has missed; in a function run
    once whose main loop it rejected, the loops of branches that never
    ran never miss, so the main loop ran in the core loop for good. A
    loop that got hot sixteen times at its back edge, in code for which
    tier 2 holds no compiled code, now compiles in the frame JIT. (Heat
    from calls doesn't count: tier 2 rejected `raytrace`'s `trace` at
    first and compiled its loop later, and taking it then cost 9%.) In
    such a loop, `all(x for x in t)` takes 4,059 instructions instead of
    8,532 (CPython 4,471) and making a generator 2,633 instead of 3,597
    (2,130). The suite's instructions and cycles are level (`float_points`,
    whose `bench` loops tier 2 rejects, retires 4% more instructions in
    0.99 of the cycles).
  - Tier 2's dynamic call of a native method bound to its exact builtin
    receiver (`groups[k].append(x)`, `parts[i].strip()`, a method read off
    a value it can't type) runs the call as the core loop's leaf lane does,
    for the kinds whose releases can't finalize anything (not a removal).
    It went through the general call with an activation shell, about 600
    instructions more. `groups[k].append(i)` with `groups` a
    `defaultdict(list)` takes 2,751 instructions an iteration instead of
    3,380 (CPython 1,853); the suite is level (`raytrace` 0.98). Tier 2's
    other dynamic calls still pay that shell: constructing a Python class
    (`ChainMap(...)`, 14,200 instructions an iteration against 9,100)
    and a dunder's dispatch.
  - A subscript of an instance whose class's `__getitem__` is a native
    method with a registered fast half (a `ChainMap`'s) runs the half
    first, found through the class's memo, as the core loop's lane does.
    The general subscript (tier 2's, a native caller's) looked the method
    up by name, built a bound method and called it. `cm["a"] + cm["b"]`
    takes 5,093 instructions instead of 7,435 (CPython 5,394) and 1,859
    cycles instead of 2,652 (1,979); building a `ChainMap` and reading
    two keys, 11,798 instead of 14,245 (9,132).
  - A module's attribute read at a compiled site (`os.path`,
    `sys.modules`, `time.time_ns` read as a value) and a module function's
    method-form load (`os.path.basename(p)`) answer in the fast helpers
    from the site's module entry while the module's dict is unchanged.
    The site's entry for a module was read but never filled, so every
    read took the slow path, and method-form loads reached the module
    entry only past `method_slow`'s preamble. Found by counting slow-path
    reads by site in `logging_mix`, where `LogRecord.__init__`,
    `findCaller` and `posixpath` read modules a dozen times a record.
    Instructions: `logging_mix`, `stdlib_utils`, `deepcopy`,
    `graph_search` and `tomllib_loads` 0.99, the suite level.
  - A compiled method call of a builtin function kept on the class and
    called through an instance (`logging.Formatter`'s
    `self.converter(t)`, `converter = time.localtime`) loads it from the
    site's descriptor memo, as a `staticmethod`'s function is, with the
    same version and shadowing checks. It went to the slow path every
    time. A method descriptor kept on a class (`app = list.append`) still
    binds, through the full path.
  - `k in d.keys()` with a plain `int` or `str` key probes the dict
    natively in the commonest-shapes helper compiled code and the core
    loop share, freeing the temporary view there when that frees nothing
    else (its dict lives on; no subclass instance rides on it). The view
    went to the general membership, which also left compiled code for the
    core loop. Over a loop, 469 instructions an iteration instead of 1,565
    (CPython 888) and 170 cycles instead of 501 (259). `len()` of a
    dict view is a leaf call too, as of the dict: `len(d.values())` takes
    656 instructions instead of 1,679 (1,053) and 219 cycles instead of
    515 (337).
  - The inliner no longer takes a callee whose loops tier 2 runs better
    (`tier2_takes_calls`: tier 2 compiled it, and its loops run more
    than a few iterations a call or call Python code), as direct calls
    already declined it. Counting every tier-2 compiled callee as warm
    (`714ecf5f`) inlined `jitkernels`' 200-iteration kernels into the
    frame JIT's `bench`, where their loops ran as the frame JIT lowers
    them: the bench gate's `jitkernels` took 35 to 47% longer on every
    platform (279M to 367M instructions). The short comprehension that
    change was for still goes in line (7,811 instructions a call against
    21,147 before it).
  - The Ubuntu bench gate's `float_math` (1.11 to 1.27 of the merge base
    over twelve CI runs) and `deque_ops` (1.05 to 1.15) were real, not
    runner noise. A throwaway workflow timed builds along the branch's
    history on `ubuntu-latest` runners, interleaved on one machine, and
    bisected each to commits; neither reproduces on this development
    host (an i9-9980HK), and the runners expose no hardware counters.
    - `float_math`: `d30367eb` counted tier 2's framed calls of loop-free
      callees toward its call-density judgment, which hands the loop to
      the frame JIT. `float_math`'s constructor and methods work on float
      fields and `math` calls, which tier 2 keeps in their lanes and the
      frame JIT boxes: the frame JIT's code took 1.27 to 1.36 times the
      merge base's time on AMD EPYC runners and 1.16 on an Intel Xeon
      (Ice Lake), against 0.89 to 0.96 for tier 2's. (On the development
      host the frame JIT's is 7% faster.) A callee whose body keeps
      floats in their lanes (a float local, field site or return, or a
      `math` intrinsic) no longer counts toward the judgment:
      `float_math` takes 0.95 to 0.99 of the merge base's time on the
      runners, from 1.14 to 1.16.
    - `deque_ops`: `f33a6f89` gave a deque a `__slots__` layout, whose
      lookup by name ran a slow path (17% more instructions), and
      `146c040b`'s fast path compared the four names at every native
      call, about 40M of the fixture's 640M instructions with the
      iterator's lookups. The deque's and its iterator's native methods
      now remember the layout they found led by their names
      (`LayoutMemo`) and compare its address: 576M instructions, and
      0.83 to 0.88 of the merge base's time on the runners, from 1.08 to
      1.18.
    - With both, the bench gate passed on three runners (two EPYC 9V45,
      one EPYC 9V74), its suite at 0.903 to 0.937 of the merge base.
  - Tried and dropped: calling a Python `__next__` from the core loop's
    `FOR_ITER` without a bound method. It skipped tier 2's direct entry,
    which the bound-method call reaches, and a warm five-item loop took
    28,800 instructions instead of 18,200 (CPython 6,100).
  - On a PGO build at `0a538196` (November 9, 2026): warm time 0.875 of
    CPython's, cold 1.007, peak memory 1.253 (`nqueens` 0.98, from 1.59 on
    the previous PGO build). The worst warm times are `async_tree` 1.45,
    `context_managers` 1.19, `logging_mix` 1.10, `deepcopy`,
    `collections_mix` and `sudoku` 1.09. Peak memory isn't heap: in
    `tomllib_loads` the live heap peaks at 6.3 MB of 19.2 MB resident
    (CPython 14.1), the frame JIT's share is about 1.5 MB though its code
    is 100 to 400 KB per workload, and the purge delay doesn't change it.
    In `async_tree` the collector costs 25 ms of the first call (CPython's
    10), and with it off the first call still takes 107 ms against 59: a
    `sleep(0)` round trip runs 19,100 instructions against 15,500 and
    16,200 cycles against 9,400, and a trivial generator's life 2,493
    instructions against 1,210 (creation about 790, each resume about 450,
    the end about 340).
  - Where a first run's extra time goes (callgrind, the cold call less a
    warm one): in `async_tree` 61% is the cycle collector, whose young
    collections grow with the pending task tree (2,000 to 33,000
    candidates as each finds nothing) until one of generation 1 walks all
    67,000 live objects, at about 1,000 instructions a candidate against
    CPython's few hundred at most. In `stdlib_utils`, `logging_mix` and
    `tomllib_loads` a third or more is code generation (spread over a dozen
    passes, no line hot) and most of the rest runs interpreted before the
    compiles.
  - `nqueens`' layout cliff was the allocator's, not the hardware's.
    At some environment sizes (padding of 128 bytes, and the pybench
    runner's frozen-cache path) every warm iteration after the first took
    about 160 ms instead of 95 and, counted natively on macOS, 12% more
    instructions; mimalloc's statistics showed 127,400 pages set up in a
    run instead of 141. mimalloc 3 keeps a page that empties only when it's
    the only page in its size class's queue, and by default it also keeps
    up to two full pages in that queue (`page_full_retain`), so the page a
    burst of short-lived objects spilled into was freed each time the
    burst died and set up again for the next one. Whether a burst crosses a
    page boundary depends on where the long-lived objects sit, which the
    environment's size shifts. The interpreter now sets
    `page_full_retain` to 0 (unless `MIMALLOC_PAGE_FULL_RETAIN` is set), so
    full pages leave the queue and the emptied page stays for the next
    burst. Over 32 environment sizes the instructions now vary by 0.6% at
    most (they varied by 7.5%); in the suite `nqueens` takes 0.84 of the
    previous build's instructions and 0.63 of its time (1.00 and 1.13 of
    CPython's), and the rest is level (time 0.987 of the previous build's
    geomean, peak memory 1.0016, instructions within 1%). Callgrind on
    Linux never showed the cliff because valgrind's own layout differs, and
    an earlier timing sweep there that seemed to was contention.
  - Tried and dropped: trimming a long-lived suspended generator's
    operand stack to its code's own depth when the collector compacts it
    (every native entry makes the native code's room again first).
    `async_tree` peaked 1 MB higher: each trim and regrowth moves the
    stack between allocation classes, and the pages of both stay partly
    used.
  - Where the rest of the memory is: imports are at parity (`import
    asyncio` 19.5 MB against 20.1, and 2,000 small functions loaded and
    run take the same footprint as CPython's), so the gap is what running
    code holds. A `Future` takes 419 bytes against 186, a loop `Handle` 505
    against 193, and an instance with three values 165 against CPython's
    96: values are 16-byte `Object`s against CPython's 8-byte pointers, and
    each object's parts (an instance's values, a future's state, a frame's
    locals and stack) are separate allocations, so the remaining gains are
    structural.
  - `random` is now faster than CPython's C module, method by method.
    Counting which compiled attribute and method sites fall through every
    memo to the general lookup, across the suite, put `Random`'s methods
    in five workloads (`chaos`, `sorting`, `scimark`, `go`, and
    `random.random()`). The generator's state lived as a `bytearray` in
    the instance's `__dict__`, which made the dictionary real, so every
    method load on a `Random` took the general path (and `vars(r)` showed
    `_mt_state`, which CPython's doesn't): it now lives in a slot no
    descriptor names. And a native method bound to its receiver that the
    leaf registry vouches runs no Python code (`random.random` is a
    module's saved `Random().random`) is called in place from compiled
    code, as the core loop now calls it too, instead of leaving compiled
    code for the core loop's general call. Instructions a call, before,
    after and CPython's: `random.random()` 3,013, 917 and 573;
    `r.random()` 1,078, 650 and 725; `r.getrandbits(8)` 1,046, 619 and
    597; `r._randbelow(10)` 2,742, 1,350 and 1,503; `r.randrange(10)`
    3,992, 2,724 and 2,381.
  - Tried and dropped: a per-thread tuple free list that every
    construction and last release used (CPython's), replacing the
    interpreter's own pool, which only the core loop's paths reach. A
    tuple built and dropped in a loop took 54 more instructions (the
    thread-local access and the deep-release guard cost more than
    mimalloc's allocation), and a caught exception 1% to 3% more.
  - Fixed: the code generator's differential fuzzer let the compiler put
    the generated function's address in a callee-saved register the test
    sequence seeds before the call, so in release builds the test jumped to
    the seed and crashed (debug builds, as CI runs them, passed).
  - Where the first call's time goes, on `stdlib_utils`: of its roughly
    160 million instructions over a warm call, about 107 million are
    compiling (75 million code generation, 11 million frame-JIT lowering, 9
    million tier-2 analysis). With the frame JIT off the first call takes
    as long, the interpreted code costing what the compiles save, so
    cheaper compiles are what shorten it. A background compile thread would
    hide them on a machine with a core to spare, but it cost 2 to 3 MB of
    peak memory when the frame JIT had one, and memory is the metric
    WeavePy trails most in.

- **Polymorphic attribute sites, yields folded in place, and call-dense
  loops back to the frame JIT** (PR #107). Instructions on Linux unless
  noted.
  - Tier 2 counts a framed call of a loop-free callee toward its
    call-density judgment, so a loop dense with method calls, constructors
    or calls taking objects retires to the frame JIT, whose direct calls
    run them about 3 times cheaper. On macOS, `o.setx(i)` went from 950 to
    321 instructions (CPython 497), `h(o, i)` from 1,281 to 361 (CPython
    513) and `O(i, 2)` from 2,251 to 1,576 (CPython 1,232).
  - A base-class method that reads the fields of several subclasses'
    instances misses its site's one-class field cache every time the class
    changes. Compiled reads now check the core loop's polymorphic entries
    for the site, and keep a second class's field beside the first.
  - A class constant read through the class (`Cls.CONST`) is answered from
    its site's stamp, in an inlined body as in a plain one, and a fused
    global read remembers the shape instead of looking the global up again.
  - Together, these took `deltablue` from 24.5 million instructions an
    iteration to 20.5 million (CPython 3.13: 17.1 million).
  - A class's `dict`, `list` or `set` read through an instance
    (`self.PREC`) is cached as the site's class entry, as a tuple was:
    `mini_interpreter` 6% fewer.
  - Compiled reads also take the site's instance-dict hint for a published
    dict (`LogRecord`'s, once `record.__dict__` is read), a named tuple's
    field from its site's stamp, and a frame's or code object's fields
    (`f.f_back`, `co.co_name`) before the general path. The named tuple's
    field took `collections_mix` 5% under its instructions before this
    work, and `urlsplit` 2%. A read the site has nothing for leaves after
    two loads, which kept the checks from costing a miss more than they
    save.
  - A generator's compiled body hands each yield its draining consumer
    takes (`list()`, `tuple()`, `set()`, `sum()`, `all()`, `any()`) to the
    consumer's sink and goes on, where it used to leave its native code at
    every yield. `set()` of an eight-item genexp went from 8,857 to 7,982,
    and `nqueens` 6% fewer.
  - An instance released through the last-release hook (compiled code's
    releases) goes back to the instance pool, as one the core loop releases
    does: `P()` of a slotted class went from 1,313 to 1,111.
  - The VM's unit tests, built optimized, hung in about one run in three
    on macOS. Every test thread took the cells' lock-free path, which only
    debug builds limited to the first registered thread. Two threads'
    plain updates of its guard count could lose one, and the next thread
    to register then spun forever, holding the GIL. Test builds now limit
    it too (12 runs out of 12 clean).
  - Measured and left: an in-line field read in plain compiled bodies
    (the inlined bodies' own) didn't pay for its code, and materializing
    `f_back` for `logging`'s `findCaller` stays about 742 instructions a
    frame (CPython builds a frame object too, for less).

- **Python `__hash__` and `__bool__` in place, and an earlier frame JIT**
  (PR #107). Calls from native code into Python stay the widest everyday
  gap (see "Next", item 11), measured again on macOS: a dict lookup keyed by
  an instance with a Python `__hash__` 2,659 instructions against CPython's
  1,033, `if x:` with a Python `__bool__` 2,748 against 1,002.
  - A class's Python `__bool__` that evaluates as a pure leaf answers the
    truth test in place, as a `__len__` did (`if x:` 2,567 to 400 on
    Linux), and a dict read of an instance key whose `__hash__` is a pure
    leaf hashes it in place and finds the key itself, as CPython's probe
    tries identity before `__eq__` (2,611 to 1,699; any other key with that
    hash takes the full path, which compares).
  - The same pure-leaf `__hash__` serves `hash(x)` (a frozen dataclass's
    2,898 to 2,109), `x in d` and `x in s`, and `d[x]` from compiled code
    and tier 2 (1,709 to 1,111).
  - The frame JIT's threshold is 200 times a code's length, from 500: over
    the suite 0.996 of the instructions (`class_creation` 0.94,
    `collections_mix` 0.93, `async_tree` 1.02) and 0.995 of the warm time.
    100 and 50 gave 0.996 and 0.995, with `async_tree` or `generators_tree`
    4% worse.
  - A lowering reserves its IR tables from the body's length (the function
    goes to code generation, so each lowering started from empty tables and
    grew them by doubling): 0.3% off a short `go` run.
  - Compiled code tests `bytes`, `bytearray`, sets, frozensets and big ints
    for truth, and concatenates two `bytes`, in place.
  - Measured and left: with both JITs off the core loop retires 1.45 times
    CPython's instructions (`go` 2.95, `mini_interpreter` 2.46), so code
    that runs before it compiles pays that; a generator's item costs 1.3 to
    1.45 times CPython's (`gen_fast_resume` and `gen_native_yield` about 310
    instructions a resume, spread over checks, the frame's move out of its
    state and back, and the native state's set-up); and a native caller's
    callback through tier 2's entry about 3,000 instructions.

- **Methods cached in locals, and `re`'s opcodes as ints** (PR #107).
  Compiling a regular expression (`re._parser.parse`) retired 2.5 times
  CPython's instructions (998,000 against 395,000 for a number pattern);
  `-X importtime` blames such compiles for much of `json.scanner`'s,
  `textwrap`'s and `tokenize`'s import time. Fixed (instructions on Linux,
  964,000 to 659,000 a parse, `test_re` 16% faster; the suite is
  unchanged, 1.001 of the instructions, as it barely compiles patterns):
  - A method cached in a local (`sourceget = source.get`, as `re`, `json`
    and `tokenize` do) went through the core loop's general call every
    time from compiled code: a bound method wasn't a direct call's callee,
    and an inlined body's guard wanted a function. Both unpack it into the
    function and its receiver first, as CPython's
    `CALL_BOUND_METHOD_EXACT_ARGS` does (8.8% fewer).
  - `re`'s opcodes are an `int` subclass (`_NamedIntConstant`) that keeps
    `int`'s hash, equality and ordering. Such an instance now hashes and
    compares as its value in the native set and dict probes (`op in
    _REPEATCODES` registered the whole call chain every time), and orders
    as its value in `min` and `max`, which also take big ints now
    (`min(hi, MAXWIDTH)`, `MAXWIDTH` being `1 << 64`).
  - `hasattr(cls, name)` of a name a class with a builtin base doesn't have
    (`asyncio.isfuture`'s `hasattr(type(obj), '_asyncio_future_blocking')`)
    is remembered per class version, as it was for builtin classes only.
  - Tried and dropped: compiling call-heated code whose loops never ran
    (tier 2 takes loops by their back edges, so `parse` stayed interpreted
    until about 5,400 calls). `raytrace`'s `Scene.trace` first sees rays
    that miss and return before its loop, and compiled that early its hit
    path left for the core loop for good: 10% more instructions.
  - `_uniq`'s `list(dict.fromkeys(items))` runs in place: `dict.fromkeys`
    over a list or tuple of keys the native probes settle is a leaf (as
    `int.from_bytes` was), those probes take tuples of `None`, ints,
    strings, bytes, `int`-like instances and such tuples (`(RANGE, (48,
    57))`), and `list(d)` of an exact dict is its keys.
  - An instance whose class has a Python `__len__` and no `__bool__`
    (`not item` of a `SubPattern`) is tested natively, its `__len__`
    evaluated as a pure leaf; `obj[a:b]` of an instance with a Python
    `__getitem__` calls it directly from compiled code, as a subscript
    did; and compiled code builds `x[a:b:c]`'s slice (`BUILD_SLICE` left
    compiled code altogether). Parse: 774,000 to 659,000 instructions.
  - `s * n` of a `str`, `bytes` or `bytearray` copied once per repeat;
    doubling the copy takes 2.5% off importing a dozen common modules
    (`b"\0" * 65536` was 65,536 calls), and reading a cached module's
    identifiers checks their text as UTF-8 once instead of at every read
    (0.9% more).
  - A frameless leaf may build a tuple of up to three items (`return (x,
    1)`, a sort key's `(-x, x)`): `map` over such a function cost 4.3
    times CPython's instructions per item through tier 2's native entry,
    and a third of that now. (A native caller's callback that isn't a
    leaf still pays tier 2's entry, about six times a frame-JIT call's:
    `statistics`' `_sum` over `map(_exact_ratio, ...)`, 1.8 times CPython.)
  - Still open: `subpattern[-1] = ...` through a Python `__setitem__`
    leaves compiled code (a switched call's result would need discarding,
    which direct calls don't do), and a raise caught in compiled code
    registers once a parse.

- **Fewer registered direct calls, and frameless bodies with raise guards**
  (PR #107). A frame-JIT direct callee runs lazily until something needs
  the core loop's view, and then it registers with every lazy caller above
  it; `WEAVEPY_BURST_STATS` counts those per workload (`deepcopy` 103,000 a
  call, `exceptions` 79,000, `logging_mix` 69,000, `closures_decorators`
  68,000) and names each site. Fixed here (instructions on Linux):
  - `deepcopy`: `copy._reconstruct` spread a generator of the arguments'
    copies into the constructor (`func(*(deepcopy(a) for a in args))`), and
    draining a generator whose body runs Python code registers. Our `copy`
    builds a list in the same order instead: 10.6% fewer instructions.
  - `logging`: `StreamHandler.flush`'s `if self.stream:` left compiled code
    for a `StringIO` (a native object the compiled truth test didn't know),
    registering the four-frame handler chain once a record; it now answers
    native objects that are always true. A `warning()` call: 5.9% fewer.
  - `f(*args, **kwargs)` forwarding a non-empty `kwargs` to a frameless leaf
    (`closures_decorators`' decorated `area(i, h=2, scale=0.5)`) binds the
    keywords on the frame instead of registering.
  - `x.__class__` of a receiver no class can override (a coroutine in
    `asyncio.isfuture`) reads its type in the compiled code.
  - A body whose only impure instructions sit on paths bound for a `raise`
    (`if bad: raise ValueError(...)`) is a frameless leaf now: such a path
    declines before anything it does is seen, and the ordinary call raises.
    `sorted(xs, key=k)` with a guarded `k`: 43,024 to 17,283 instructions
    (an unguarded key 14,543).
  - The generic dispatch's check whether a builtin needs the interpreter (65
    name comparisons) is memoized by the name's address.
  - Compiled code builds tuples of up to 16 items (it left for the core loop
    past three: `findCaller`'s `return co.co_filename, f.f_lineno, ...`,
    another 1.8% off a `warning()`), and runs `DICT_UPDATE` (`{**a, **b}`
    32% fewer instructions, a closure's `cb(*args, **kwds)` 10%, an
    `ExitStack` with a callback 3%).
  - Tried and dropped: evaluating an `enum.property` `__get__` frameless
    from the core loop's descriptor lane (its evaluations declined, and that
    lane doesn't count declines toward giving up: 4.7% more on
    `Color.RED.value`).
  - A memory-safety fix the `__class__` read uncovered: with `isfuture` no
    longer leaving compiled code, `test_eager_task_factory` crashed (on
    Linux, at exit in mimalloc's free lists; valgrind found reads of a
    returned native frame's `LeanAct` from the pending list). A lazily
    running activation whose native body runs Python code (`create_task`
    starting an eager task) registered only once that code's own compiled
    calls were done, so its pending entries went on top of newer ones, and
    a newer entry's exit, finding someone else's on top, left its own
    behind. A state now remembers the lazy activation that was running when
    it took `lazy_top` (`State::outer_lazy`), and registering it registers
    that one first. The same crash followed any binary of the branch once
    `isfuture` ran to its end in compiled code.

- **Calls into builtins from frameless code and `functools.partial`** (PR
  #107). Found by a sweep of about 70 everyday operations against CPython
  3.14 (instructions on macOS, before and after, with CPython's):
  - `partial(operator.add, 1)(2)`: 3,944 to 977 (602). The core loop's
    partial lane took only Python callees, so a builtin one went through
    the generic call; it now runs a builtin's leaf half over the merged
    arguments. `operator`'s arithmetic functions have leaf halves for two
    plain ints or floats, so `operator.add(1, 2)` itself fell from 675 to
    508 (473).
  - `hash(obj)` with `def __hash__(self): return hash(self.x)`: 3,460 to
    2,210 (966), and storing such an object as a dict key 5,463 to 4,238
    (1,006). `hash`'s fast half wasn't on the list a frameless body may
    call, so the body ran framed, through a nested interpreter loop. A body
    whose first frameless evaluations all gave up (its global sites can
    resolve only after those first calls) now retries one call in 1,024,
    where it used to stop for good.
  - `{x for x in xs}`: `SET_ADD` probed the set twice for a new key; a
    comprehension of eight ints went from 5,820 to 5,272 (Linux).
  - `list(d.items())` of 20 entries: 15,521 to 7,591 (Linux; CPython 3.14
    about 7,200 on macOS). Draining a view stepped its iterator, with the
    mutation guards, an item at a time; nothing runs that could change the
    dict while a view drains, so the entries copy over in one pass. A
    native iterator drains under one borrow too (`list(enumerate(xs))` 6.6%
    fewer instructions).
  - Compiles: the code generator's SSA tables and the tier-2 analyzer's maps,
    all keyed by small integers, hashed with SipHash (2.5% of a cold
    `stdlib_utils` call); they now use an Fx hash. A cold call of
    `class_creation` retires 3.8% fewer instructions, `stdlib_utils` 1.8%.

- **`contextmanager`, exception construction and `len()` in compiled code**
  (PR #107). Instructions a call on Linux (callgrind), before and after:
  - A `with` of a `contextlib.contextmanager` function: 13,458 to 11,410.
    `__enter__` deleted three attributes (`del self.args, self.kwds,
    self.func`), and a deletion gives the instance private attribute names
    (an allocation each), so every later `self.gen` read missed the compiled
    code's layout guard (about 1,300 instructions of misses a `with`). Our
    `contextlib` now clears them to `None`, which releases them as early.
    `del` on an instance attribute stays this costly elsewhere (see Next).
  - `E("m")` of a Python exception subclass with neither `__init__` nor
    `__new__`: 2,486 to 1,816 (CPython 3.13 about 1,200); one whose
    `__init__` calls `super().__init__()`: 4,940 to 4,149. Compiled code's
    constructor call declined exception classes and fell back to the generic
    call, which reached the same native construction through four more
    layers. It now builds the instance and its `args` in place, and seeds
    `args` before entering a Python `__init__`.
  - `len(local)` in frame-JIT code (a generator body, say): the site fused
    the call but never filled its global cache, so every execution missed
    into the full load (about 330 instructions). The cache now remembers the
    fused shape, and the guard's hit computes the length.

  Over the suite the release build retires 0.992 of the instructions it did
  before (`unpack_sequence` 0.87, `context_managers` 0.92, `sudoku` 0.96,
  `exceptions` 0.98), and no workload more.

- **Slow paths found by timing everyday operations against CPython** (PR #107).
  Instructions a call, before and after, with CPython 3.14's:
  - Reading an attribute of an instance whose class defines `__setattr__` (a
    frozen dataclass, say): 692 to 83 (244). The specializer treated a custom
    `__setattr__` as overriding reads too, so every such read missed its
    cache; only a custom `__getattribute__` (or a `super` proxy) now keeps a
    read off the cached shapes.
  - `D()` for a `dict`, `list` or `set` subclass that keeps its base's
    allocator and `__init__`: 4,169 to 1,756 (1,168). The instance plan now
    knows that call is the allocation with an empty payload, where it built a
    bound `dict.__init__` and called it with no arguments.
  - `f"{s!r}{x!r}"` of a string and a float: 3,787 to 1,729 (3,503). The core
    loop converted ints in line but sent strings and floats to the full step.
  - `import decimal` no longer imports `_pydecimal` for its rounding-mode
    strings, which the compiler interns anyway (87 to 83 million), and the
    intern table hashes with Fx rather than SipHash.

- **`ast.parse` without the spec, and cheaper class creation** (PR #107).
  `compile(..., PyCF_ONLY_AST)` built a tree of spec dicts that
  `ast._from_spec` then walked, calling `cls.__new__` (a Python frame) and
  `setattr` per node and field: 78% of `ast.parse`. While the `ast` module,
  its builder and its node classes are as defined, the parse now builds the
  instances itself, with the same attributes in the same order, and anything
  patched (a class's `__new__` or `__setattr__`, a data descriptor, a
  finalizer, the registry, a tracer) still sees every call through the spec
  path. Boxing `Arguments` in `Lambda` brought `Expr` from over 200 bytes to
  72. `ast.parse` of CPython's `ast.py` went from 16.6 ms to 1.75 ms (CPython
  3.32 ms), and of a three-line source from 108 us to 14.5 us (CPython 17.3
  us). For classes: `type.__prepare__` and a no-op `object.__init_subclass__`
  aren't called; a metaclass's function read through a class, `cls.__class__`
  and `isinstance`/`issubclass` under a metaclass that keeps `type`'s hooks
  take leaf paths; `getattr(cls, '__dunder__', default)` proves a miss without
  building an `AttributeError`; and the frame JIT runs set literals. A class's
  base kept a dead `Weak` for every discarded subclass, which pinned each
  `TypeObject`'s memory; those are now pruned. `class K: pass` went from 7.9
  us to 4.7 us (CPython 5.8 us).

- **A code generator of our own** (PR #107, `perf/beyond-parity`). The frame
  JIT ran Cranelift at `opt_level=none`, paying about 11,000 host instructions
  and a kilobyte of working memory per IR instruction for register allocation,
  and tier 2's optimizer no longer paid for itself (scimark 309M instructions a
  call with it, 317M without). `crates/weavepy-codegen` takes the same SSA
  input through Cranelift's builder names and emits x86-64 (System V and Win64)
  or AArch64 code in one linear pass: block-local register allocation, register
  state carried down single-predecessor chains, merge blocks entered in the
  first edge's state, a few values pinned in callee-saved registers, and guard
  exits laid out of line. A simplification pass folds constants, divides by
  constants with magic numbers, drops trivial phis and identities, and threads
  jumps through empty blocks. All three JITs use it, so Cranelift and the
  vendored regalloc2 are gone (the binary is 6 MB smaller), as are the
  background compile queue, the Cranelift warm-up thread and the separate
  compile heap. Compiles cost about a quarter of what they did, so the frame
  JIT's threshold falls from 2,000 to 500 heat per instruction. A differential
  fuzzer compiles random functions, compares them with an IR interpreter, and
  checks that callee-saved registers survive each call.

- **One bind for every direct call** (PR #86, `perf/cheap-calls`). A call
  between compiled functions, positional or keyword, with defaults or
  cells, binds through one path (`frame_jit::direct_enter`) into an
  ordinary `InlineAct`; `core_bind_kw_direct`, `bind_call_cells` and the
  `DIRECT` variant of `core_bind_plain` are gone. Instructions are within
  0.3% of before. This replaced a first attempt, light activations that
  skipped the switch and the pending list (`go` 0.94 of before), because
  anything that switches activations had to reify them first: that kept
  constructors, generator resumes and builtin lanes off them, needed a
  frame swap and 15 reify points, and borrowed code a reassigned
  `__code__` could free mid-call.
- **In-line subscripts of stack-held sequences and closure-cell reads**
  (PR #87, `perf/jit-coverage`). Instructions: `nqueens` 0.958,
  `sudoku` 0.985, `generators_tree` 0.990.
- **Cheaper exceptions** (PR #88, `perf/exceptions`). An unwound frame's
  object is built only when something reads it, a raise settles its
  handler and class checks once, and exceptions are built with their
  slots in place. A raise caught one frame up costs 6,275 instructions,
  down from 8,179 (CPython 2,984). Instructions: `exceptions` 0.901,
  `context_managers` 0.979, geomean 0.992.
- **Cheaper young collections** (PR #89, `perf/gc-young`). A static
  visitor in place of a `dyn` closure, no reference counting during the
  walk, direct walks of generator frames and futures, one fewer pass.
  The collector's cost on `async_tree` fell about 43% (the workload 0.92);
  geomean 0.994.
- **Cheaper generator creation, `send` and teardown** (PR #90,
  `perf/gen-lifecycle`). `send` takes the fast step, finished frames and
  generator objects are recycled whole. `send` costs 1,243 instructions,
  down from 1,963 (CPython 985). Instructions: `coroutines` 0.853,
  `generators_tree` 0.976, geomean 0.991.
- **Chunked frame-JIT compiles** (PR #91, `perf/jit-memory`). A body that
  lowers to more than 2,400 IR instructions compiles in chunks, cut where
  the fewest loops cross (weighted by nesting) and chained without the
  core loop. Peak RSS falls by 1 to 4 MB (`tomllib_loads` 31.6 to 27.8
  MB), the suite's RSS ratio from 1.773 to 1.725 on a quick build, at
  neutral warm time (0.995). Even-sized chunks cut through loops and cost
  `tomllib_loads` 6.5%: a crossing costs about 100 cycles.
- **Frameless container helpers** (PR #92, `perf/subscripts`). The
  commonest subscripts, item stores and `in` tests run through small
  helpers picked in line by tag, shared by compiled code and the core
  loop. `d[str]` costs 169 instructions, down from 217 (CPython 175);
  `defaultdict` `d[k] += 1` 681, down from 1,257 (CPython 714).
  Instructions: `sudoku` 0.892, `nqueens` 0.958, geomean 0.988. It adds
  about 1,100 lines.

- **RFC 0078 stage 1** (PR #93, `perf/activation-stack`). A frame's
  operand stack and locals are types of their own (`frame_slots.rs`):
  `FrameStack` with the operations frames use, `FrameLocals` with each
  way the VM reaches the locals named (`shared()` for frame objects and
  shells, unguarded `slots()` and `as_mut_ptr()`, and `storage()`, the
  vector itself, at 29 binding sites that stage 2 replaces). Neutral
  (instructions 0.997).

- **RFC 0078 stage 2: lazy direct calls** (PR #94, `perf/activation-records`,
  stacked on #93 and #86). A direct call's callee is bound but not
  registered with the core loop or the spine until its native code leaves
  for the core loop, a helper uses the switch for it, or something links a
  newer activation onto the spine or reads it (`register_lazy`,
  `Interpreter::settle_lazy`). About 88 instructions fewer per direct
  call: `go` 0.960, `tomllib_loads` 0.982, geomean 0.997.

- **`functools.lru_cache`** (PR #95, `perf/lru-cache`): state in the
  wrapper's slots, hits answered at the call site, misses run as ordinary
  calls with a pending store. A hit costs 614 instructions against
  CPython's 859; `closures_decorators` 0.690.
- **Library and compile paths** (PR #96, `perf/stdlib-paths`): bound-method
  expansion, class attributes read through instances cached at the site,
  never-run blocks left to the core loop, `isdisjoint`, struct sequences,
  `str()` with a Python `__str__`. `logging_mix` 0.943, `tomllib_loads`
  0.952.
- **Call shapes** (PR #97, `perf/call-shapes`): one fill for extended
  parameters, one by-name keyword binder, `partial` inline, static and
  class methods cached. The 26 call micro-ops' geomean goes from 1.42 to
  1.20 times CPython.
- **`with`, locks and asyncio** (PR #98, `perf/with-async`): lock methods
  on the lock types, the running task per thread, `del obj.attr` and
  `LOAD_SPECIAL` cached and compiled, native-method load caches, idle
  collections pacing the older generations. `async_tree` 0.864,
  `context_managers` 0.907.

**Merged** (October 23). The agents' PRs went first, then the RFC 0078
stack (#86, #93, #94) on top of them. CI's bench gate caught two
regressions the workload suite doesn't cover, both fixed before merging:
`dict_ops` 1.3 to 1.4 times slower in #96 (never-run blocks pruned in code
a loop made hot mid-call; pruning now applies only to code compiled from
call heat) and `call_overhead` 2.2 to 2.6 times slower in #97 (charging
keyword calls to tier 2's call budget retired mixed loops to tier 1; that
commit was reverted). #99 pins python-dateutil in its ecosystem selftest,
whose 3.0.0 release broke every run's shard 2 of 3. Merging #97 onto #86's
single bind path took a port of its extended-parameter binding into
`direct_enter`.

**Checkpoint, PRs #86 to #92 merged together** (PGO, October 21, before
#91's cost-aware cuts): against CPython, warm 1.24 to 1.27 (two runs),
cold 1.45, peak RSS 1.62 (from 1.276, 1.506 and 1.710). Head to head with
`main`'s PGO build in one session the warm geomean is 0.991; wall time on
this host moves by several percent between runs, so only the instruction
counts (about 0.95 of `main`) and RSS are firm. `tomllib_loads`' 12%
slowdown in that run was the even-sized chunks, since fixed.

- **PR #101, `perf/beat-cpython-everywhere`** (October 2026). Instructions
  1.245 to 1.157 times CPython's (0.929 of the base); the largest moves
  are `sqlite_queries` 1.39 to 0.92, `coroutines` 1.45 to 1.13, `sorting`
  1.26 to 1.03, `mini_interpreter` 1.78 to 1.50, `stdlib_utils` 2.16 to
  1.86, `deepcopy` 1.70 to 1.49, `raytrace` 1.36 to 1.18, `chaos` 1.11 to
  1.00. In order of effect:
  - *Lazily awaited coroutines.* `await f(...)` of a plain coroutine
    function runs its body as a lazy direct call from a parked frame box;
    the coroutine object is made only if the body suspends, raises or is
    observed (`frame_jit::lazy_await`, `Interpreter::lazy_coro_materialize`).
    An await costs about 900 instructions against CPython's 1,007 (2,093
    before).
  - *Native libraries.* Every prepared sqlite3 statement is cached (a
    cursor used to finalize its own, so `executemany` reparsed per row);
    tuple sort keys, bisect and heapq compare in place; base64 a group at a
    time; regex alternatives that can't start are skipped; one-pass
    printf flags; ASCII translate; struct and int/bytes without staging;
    bytes keys stay native in dicts and `lru_cache`.
  - *Calls.* Leaf methods run in place from compiled code at about
    CPython's cost (`h_leaf_method`); leaf callees run in place at every
    frame-JIT site; keyword calls collect `**kwargs` and `dict(k=v)` from
    the names tuple; spread and empty-`**kwargs` forwarding calls bind as
    direct calls; `type(x)` and `LIST_EXTEND` stay in compiled code;
    callees of compiled code compile after about 500 switched calls.
  - *Construction.* Proven store-only classes construct from the call
    site (`h_call_ctor`); a Python `__new__` and its `__init__` run as
    inline activations; native methods called through their class, `super()`
    sites and `object.__new__` take lanes.
  - *Attributes and dunders.* Python `__getitem__`, comparisons and binary
    operators are called directly from compiled code; class attributes are
    read through instances in line; the class leaf-attribute cache places
    keys independently of build layout, and its special-method keys no
    longer evict each other; the type cache reads without a borrowed
    thread-local; always-true instances answer truth tests in line.
  - *Tier 2.* No compiles that run nothing natively; pair loops of
    objects with little typed work go to the frame JIT (scalar pairs and
    arithmetic-heavy ones stay); repeatedly failing entries hand calls
    back; cheaper string index, tuple builds and sequence steps.
  - *Generators.* A generator expression's generator is made at its
    `MAKE_FUNCTION`; `itertools.chain` of sequences drains in one pass.
  - *Memory and start-up.* mimalloc maps its 4 MiB pages and large objects
    from the OS (peak RSS 1.694 to 1.648 times CPython's on a quick build;
    `async_tree` rises); regalloc2 is vendored with tighter capacity hints
    (heap peak about 1 MB lower on JIT-heavy workloads); the code
    generator warms when the first code gets halfway hot (`-c pass` peak
    RSS 14.0 to 11.4 MB).
  - *Correctness, found along the way* (each with a regression test): a
    tier-2 constructor that skipped a Python `__new__`; `object.__init__`
    and `object.__new__` checks called unbound; built-in subclass reprs in
    containers; a class's truth ignoring its metaclass; late `__del__` after
    attribute reads and truth tests; tier-2 pins outliving weak references;
    a warm pure leaf given a surplus positional; a cached class attribute
    that was an instance's shadowing value (`test_tarfile`); compiled list
    `+=` building a new list. `tests/regrtest/test_override_fast_paths.py`
    and `test_value_fast_paths.py` are differential harnesses that run
    overrides and values hot under five JIT settings against CPython's
    output.
- **PR #102, `perf/step-change`** (October 2026), stacked on PR #101. Warm time
  0.919 of PR #101's, cold 0.893, peak memory 0.908, instructions 0.897 (PGO, one
  session; instructions on a quick build). Direct calls on records and small
  callees in line have their own entries below. In the order they landed:
  - *Background code generation.* The frame JIT lowers a hot body on the
    interpreter's thread and queues the Cranelift function for one worker
    thread, which generates the machine code while the interpreter keeps
    running the body; the interpreter installs finished code at its
    warm-up checks (`frame_jit/queue.rs`). The queue holds at most 8 jobs
    or 24,000 IR instructions, `fork` waits for the worker to finish and
    exit, and `WEAVEPY_JIT_SYNC=1` compiles synchronously (the VM's unit
    tests and the regression tests that force early compiles set it). A
    body of 160 or more instructions is lowered lean at once instead of
    after a full lowering that always came out too large.
  - *Lazy generator resumes.* A compiled generator body resumed from
    compiled code or the core loop runs from its consumer's native code,
    its activation a record on the native stack, as direct calls run
    (`for`, `next()`, `send()`, `yield from`, `await`); a parked
    `yield from` chain resumes at its innermost generator, and chains up to
    three deep level by level; inlined `list`, `tuple`, `all` and `any` of a
    generator expression drain it in one step; a hot loop-free generator
    body now compiles. Instructions: `generators_tree` 0.836 of PR #101's,
    `nqueens` 0.899, `context_managers` 0.949, `sudoku` 0.962,
    `coroutines` 0.965.
  - *A smaller frame JIT.* Most object operations call one helper through a
    site pointer, helpers write their own exit state behind one shared tail, and
    chunks come from a static estimate: IR 0.434 of before, machine code 0.462,
    lowering time 0.24, code generation 0.42. Instructions 0.982, peak memory
    about 0.96, wall time about even.
  - *Reference counts.* Every counted variant's pointer addresses its strong
    count, and with the bias held an update is one plain instruction, so a clone
    or release is a compare and an `inc` or `dec`. Instructions 0.969, with no
    workload higher.
  - *Lazy function bodies.* A cached function's body decodes when it first runs,
    so an unrun function costs 160 bytes rather than 384 and its vectors, and
    compile memory has an arena of its own that goes back to the OS. Peak memory
    0.902, instructions 1.010.
  - *The young collector and generators' ends.* Young sets record their position
    in the object, passes that find nothing back off, a native caller's step
    enters native code directly, and the end of a generator builds no
    `StopIteration` to catch. `async_tree` 0.86, `generators_tree` 0.96.
  - *Comparisons, class attributes and raising.* Comparisons that need no dunder
    stay in compiled code (`a != b` 6,884 instructions to 591), `__class__`,
    `__mro__` and friends are answered at the attribute site, and `raise C` costs
    3,403 against 5,953. `exceptions` 0.93, `class_creation` 0.96.
  - *Linux's first arena.* Its first 16 MiB go without huge pages (see "Memory on
    Linux").
  - *Correctness, each with a regression test.* A frame's values release in
    CPython's order, the last local first, on every path (they went forward);
    `gc.callbacks` fires for automatic collections (it never did); a
    `StopIteration`'s value survives native iterators; `KeyError` from `%` and
    `str.format` holds the key, not its repr; `1.0 == x` and `True == x` no longer
    run an `int` subclass's `__eq__` first; tier 2's `FOR_ITER` runs a finished
    generator's finalizers before the next statement.
  - *Code layout.* The checked-in order file had gone stale (484 of its
    5,050 names matched, since names embed crate hashes); the host targets
    now link through `scripts/link-ordered.sh`, which remaps the order onto
    each link's own symbols, and the order covers start-up and what 19
    workloads run (`scripts/extend-order-file.py`). On x86-64 Linux, lld
    gets it too (`--symbol-ordering-file`).

- **Direct calls on per-thread records** (`frame_jit/records.rs`). A direct
  call between compiled functions runs on a record from a per-thread stack:
  its `State` and a parked activation slot, kept between calls with their
  per-thread fields and buffers in place. No `State` is rebuilt, no slot comes
  from a pool, and the callee's code takes no count (a `__code__` assignment
  settles first). The function stays in its slot on the caller's stack; the
  recursion guard, the caller's sync and the switch and spine links wait until
  something looks (`records::commit`). A compiled body records its entry on
  its code (`JitHint::set_direct`), so a call site caches nothing and a
  megamorphic site costs what a monomorphic one does. Compiled code enters
  through `h_direct_enter`, calls the callee's native code itself and finishes
  through `h_direct_leave`; a clean return writes nothing to the state
  (`REC_RET`). Constructors run `__init__` on a record, and native bodies, leaf
  and generator spreads leave a lazy callee lazy unless Python code looks. A
  leaf callee compiles and runs through its body when compiled code calls it,
  so `h_leaf_method` is gone. Against the branch it merged (quick builds):
  instructions 0.976 (1.113 to 1.086 of CPython), `go` 0.77, `tomllib_loads`
  0.90, `context_managers` 0.90, `raytrace` 0.93, `mini_interpreter` 0.93,
  `deepcopy` 0.94, `coroutines` and `chaos` 0.95; `collections_mix` 1.03,
  `oo_patterns` and `unpack_sequence` 1.02. Wall time over `context_managers`,
  `deepcopy`, `go`, `mini_interpreter` and `raytrace` 0.856.

- **Small callees in line** (`frame_jit/inline.rs`). A `CALL`, a fused method
  call, an operator method or a property getter whose site settled on a small
  callee lowers its body into the caller, the callee's frame on the caller's
  operand stack, guarded by the callee's code or the receiver's class version.
  Anything that needs a frame builds the real activations and leaves for the
  core loop (`h_inline_exit`, `h_inline_left`), and a site that leaves too often
  turns itself off. `WEAVEPY_FRAME_JIT_INLINE=0` turns it off. On top of records
  (quick builds, off against on): instructions 0.974 (1.054 to 1.026 of
  CPython), warm wall 0.975, whole-process cycles 0.988, peak memory 1.012.
  `raytrace` 0.70 instructions and 0.73 wall, `oo_patterns` 0.95 and 0.87, `go`
  0.86 and 0.91, `chaos` 0.91 and 0.91, `mini_interpreter` 0.89 and 0.95; the
  others are within noise, and `mini_interpreter`'s memory grows 10%. Didn't pay:
  a larger compile budget (320 against 160 instructions a caller), longer bodies
  (100 against 64), and a recursive callee in line at a polymorphic site.

## What the measurements say

- **The battery's whole-case profile is flat** (November 14, callgrind
  over all 54 cases with synchronous compiles). The core loop's own body
  is 4.9% of the instructions, allocation and release about 7%, and no
  other function passes 2%; the layers around a native caller's call into
  Python are 2.5%, and compiling about 2% (9% to 14% in the shortest
  cases). What gave way was operation-level: a case broken into single
  operations and each counted against CPython shows one or two at 3 to
  9 times, a general path taken where a cached or native one was
  missing. Two measuring traps: a breakdown script's loops must each sit
  in a function of their own (one function with an `if` per case runs
  them interpreted, 3 times slower), and short runs under load measure
  loops still waiting for their background compile.
- **A call from native code into Python costs four or five times a call
  from compiled code** (November 13). The same `__eq__` body costs 2,200
  instructions called directly from a compiled `COMPARE_OP`, 4,080 when
  tier 2 runs the loop and compares through its generic helper, and
  about 400 an element in `x in xs` against CPython's 160. The nested
  entry is `call` to `call_python` to `call_python_bound` (190
  instructions), tier 2's direct-entry probes (`try_call_native_direct`,
  `direct_entry_for`, `callee_guards_hold`, `guards_hold`: 310),
  `pooled_locals_from_args` and `lean_frame` (120), `run_frame_lean_impl`
  (190), `quiet_native_step` (170) and `retire_lean_frame` (140): about
  1,500 instructions around a body a direct call enters in 300.
  Everything native that calls back pays it: `list.__contains__`,
  `sorted(key=...)`, `min` and `max`, `map`, dict lookups through a
  Python `__hash__` or `__eq__`, and tier 2's generic operations.
- **Tier 2 takes loops it runs slower than the frame JIT would.** `if a
  == b: k += 1` over two instances: 4,080 instructions an iteration
  with tier 2, 2,400 with `WEAVEPY_TIER2=0`. The counter makes the loop
  tier 2's, and the instance work in it then goes through helpers that
  make nested calls. The same loop without the counter was the frame
  JIT's all along.
- **`dataclasses.asdict` and `replace` have no cliff.** 43,600 and
  32,200 instructions a call against CPython's 15,600 and 12,000, and
  the profile is flat: fourteen class-attribute lookups by name at 115
  instructions each (`hasattr(type(obj), "__dataclass_fields__")` and
  its kin), thirty-five global reads at 39, four general calls at 370, a
  generator and three comprehensions. Nothing is past 4% of the total.
- **The suite is not the workload** (November 13). The everyday battery's
  first run, WeavePy's time over CPython's, best of three runs a case, on
  a loaded machine:

  | Case | Ratio | Case | Ratio |
  | --- | ---: | --- | ---: |
  | `class_features` | 7.9 | `os_stat_exists` | 2.7 |
  | `enum_dataclass_ops` | 7.6 | `csv_ops` | 2.5 |
  | `threading_queue_ops` | 5.8 | `bigint_ops` | 2.2 |
  | `os_listdir_walk` | 4.8 | `glob_fnmatch` | 2.2 |
  | `file_read_binary_chunks` | 4.8 | `collections_ops` | 2.2 |
  | `context_managers_generators` | 4.0 | `asyncio_ops` | 1.9 |
  | `inspect_typing_ops` | 3.8 | `shlex_ops` | 1.9 |
  | `email_html_ops` | 3.6 | `decimal_fraction_ops` | 1.7 |
  | `configparser_ops` | 3.5 | `math_ops` | 1.7 |
  | `exceptions_ops` | 3.5 | `difflib_ops` | 1.6 |
  | `datetime_time_ops` | 3.4 | `heapq_bisect` | 1.5 |
  | `bytes_ops` | 3.4 | `urllib_parse_ops` | 1.5 |
  | `pathlib_ops` | 3.2 | `logging_ops` | 1.4 |
  | `argparse_ops` | 3.0 | `pickle_copy_ops` | 1.3 |
  | `uuid_secrets_ops` | 2.8 | `sort_ops` | 1.2 |
  | `weakref_gc_ops` | 2.7 | `str_format_ops` | 1.1 |
  | `itertools_functools` | 2.7 | `json_ops` | 0.72 |

  Ahead: `re_ops` 0.74, `json_ops` 0.72, `xml_etree_ops` 0.66,
  `subprocess_ops` 0.61, `list_dict_basics` 0.87, `sqlite_ops` 0.90.
  Geometric mean over 53: 1.83.
- **Where a slow case's time goes is usually one operation.** Broken down
  by instruction count against CPython, a case's loop is mostly at 1.0 to
  1.5 with one or two operations far out: for `class_features`,
  two-argument `super(C, o).attr` (8 times), `getattr(o, "prop")` (3.4),
  `type(o).__name__` (3.2), `issubclass` against an ABC (2.5); for the
  threading case, `lock.__enter__` read by name; for directory walks, a
  `stat` per entry. Each was a general path taken where a cached or
  direct one was missing, 3,000 to 10,000 instructions flat across the
  attribute and call machinery with no hot function.
- **The battery's wall-clock ratios are worse than its instruction
  ratios.** `class_features`' loop, measured directly after this PR's
  fixes: 35,500 instructions and 27,000 cycles an iteration against
  CPython's 14,600 and 5,800 (2.4 times the instructions, 4.6 times the
  cycles; 1.32 instructions a cycle against 2.51). It isn't warm-up: the
  eighth run of the loop takes what the first does. And it's more than
  the sum of its parts: each of its seventeen operations alone runs at
  2 to 3 instructions a cycle and they add up to 13,600 cycles, half of
  what the loop takes with all of them in it. The general paths are
  where the instruction-cache footprint is (see the next entries), so a
  loop that crosses several of them pays again for each. By cycles
  against CPython, alone: two-argument `super(C, o).attr` 14 times
  (10,100 instructions), `type(o).__name__` of a class with an ABC base
  4.9, `getattr(o, "prop")` 4.0, `o.prop = v` through a setter into a
  slot 3.1, `3 in o` 2.5, `issubclass(C, AnABC)` 2.4.
- A second run of the battery after this PR's fixes (also on a loaded
  machine): 1.81 over 54 cases. `os_listdir_walk` 4.8 to 1.6,
  `class_features` 7.9 to 5.1, `enum_dataclass_ops` 7.6 to 5.7,
  `context_managers_generators` 4.0 to 2.8, `exceptions_ops` 3.5 to 2.7,
  `file_read_binary_chunks` 4.8 to 2.9; the library cases
  (`configparser`, `inspect` and `typing`, `email`, `datetime`,
  `weakref`) didn't move, as nothing here touched them.
- Per-operation instruction counts still open after this PR's fixes
  (WeavePy against CPython): `Color["RED"]` 3,860 against 620, `Color(1)`
  6,180 against 2,660, a dataclass `==` 6,820 against 1,850 and `<` 8,170
  against 2,040, `dataclasses.asdict` 47,200 against 15,100, a
  `__setattr__` hook 6,790 against 1,830, `queue.SimpleQueue` put and get
  13,500 against 830 (CPython's is C, ours the Python fallback), a
  thread's start and join 11,900 against 1,850, `f.read(8192)` 2.6
  times, `b"%d" % n` formatting 2.5 times, `dict(zip(a, b))` 2.1 times,
  `*args` forwarding 2.1 times, `os.stat` 1.6 times.
- **A libc `atexit` hook costs a short process 800 page faults on macOS.**
  Registering one for standard output's buffer added 5% to a small
  script's instructions (3 MB more resident at exit); the bench fixtures
  showed it as 4.6% across the board. The interpreter's exits flush
  explicitly instead (`vm_singletons::exit_process`).

- **The suite is saturated; single operations aren't** (November 12, the
  PGO build at `11c293b4`).
  - Every workload that trails CPython warm retires fewer instructions
    than CPython and more cycles: `async_tree` 0.85 of the instructions
    at 1.62 instructions a cycle against 2.37, `class_creation` 0.73 at
    0.73 against 1.06, `tomllib_loads` 0.88 at 1.48 against 1.88,
    `context_managers` 0.91 at 1.92 against 2.43, `exceptions` 0.86 at
    1.99 against 2.49, `sudoku` 1.01 at 2.08 against 2.33
    (`target/pc/warmic.py`). So instruction work on those workloads has
    run out; what's left is how much code and data a unit of work
    touches.
  - A simulation with this machine's second-level cache (256 KB, 4-way)
    as the last level puts numbers on it for a build without PGO: a warm
    call of `async_tree` takes 3.2 million instruction misses there
    against CPython 3.13's 0.25, `tomllib_loads` 6.7 against 0.8,
    `class_creation` 5.9 against 1.4, with the data misses level except
    `async_tree`'s third-level ones (0.55 million against 0.08). A
    machine with a larger second-level cache (most newer ones) pays less
    of this.
  - `async_tree`'s third-level misses are memory: its peak footprint is
    39.7 MB against 28.6, about 3.2 KB a task against 1.8. A coroutine is
    five allocations (the object 80 bytes, the frame 112, the shared
    locals cell 48, the locals and the operand stack), a future 336 bytes
    against 187, an event-loop handle 440 against 193, a task 1,082
    against 704. One allocation per frame, and a future's task-only
    fields kept apart, are what would close it.
  - `async_tree`'s peak footprint has two values, and the PGO build at
    `d1f48c5c` reads the high one: 49 MB in most runs against 40 MB for
    the build at `11c293b4`, for the same code built without PGO (quick
    and plain release builds: 40), and for a PGO build of the earlier
    code with the same profile and toolchain (40 to 41). The difference
    is transient (the regions read alike once the calls are over) and
    goes away with `WEAVEPY_TEXT_TRIM_REST=0` (39.8), with tier 2 off
    (41.5), or with a purge delay of 50 ms or less (38.9, for 13% more
    cycles and half again the page faults). So it's the allocator taking
    fresh arena ranges while freed ones wait out the 500 ms a large
    heap's ranges stay resident (see `alloc::note_resident`), tipped by
    when this build's first calls allocate. `float_points` reads 5%
    higher the same way. Not understood further than that.
  - Locked instructions aren't the suite's gap: 1 in 1,200 to 1 in
    650,000 instructions a warm call before the fix above, at most 3% of
    a workload's cycles (`context_managers`, most of it `threading`'s
    locks, which CPython pays too).
  - Single operations are where WeavePy is still behind. Over the 153
    operations the geometric mean is 0.97 of CPython's instructions.
    The largest gaps, in instructions an operation over CPython's:
    `zip` over two tuples 440 an element, `Color(1)` on an `Enum` 3,960,
    a dict comprehension of 20 items 2,400, `enumerate` 180 an element,
    `dict.update` and `dict.copy` of 20 items 1,800 and 1,360, a
    `functools.partial` call 890, `Color.RED.value` 1,850, an
    `OrderedDict` store 730 in tier 2 (150 in the frame JIT),
    `str.lower()` of 176 characters 640, `f(*t)` 620, a list
    comprehension 600, a raise caught in the same frame 570, a `*args`
    call 310. What several share: a small tuple costs about 250
    instructions to build and free (CPython about 100), a new container's
    registration with the collector 126 (`GcState::defer_container`), an
    attribute read that finds a Python descriptor takes the full miss
    path every time (about 700 instructions before `__get__` runs), and
    tier 2's `for` over a value it has no type for calls a 66-instruction
    helper an element.

- **Where an object-heavy program loses to CPython** (November 12,
  `deltablue`, the one bench fixture that does: 1.5 times CPython's time
  in CI). On a quiet machine a run of 50 iterations takes 99 ms against
  68, in two parts.
  - Steady state is 1.63 ms an iteration against 1.33, on 0.93 of the
    instructions: 2.3 instructions a cycle against 3.0. Cachegrind's
    simulation gives 287,000 instruction-cache misses an iteration
    against 14,000 (CPython's whole loop fits its first-level cache, a
    0.08% miss rate), and 185,000 data-cache misses against 53,000.
    Compiled code is 38% of the instructions and 44% of those misses: the
    program's 1,064 bytecode instructions become 47,000 IR instructions
    and 220 KB of machine code, since a callee's whole tree is lowered
    again into each caller (each of three `__init__`s carries 13 to 17
    KB). Inlining still pays for itself: without it the program retires
    44% more instructions, because a call that isn't in line costs about
    250.
  - A quarter of the instructions are attribute reads that go through a
    helper: 53,000 calls an iteration at about 72 instructions each. They
    are reads in inlined bodies at sites that have seen several classes
    (160 of 252 field sites: a base class's methods run on four
    subclasses), which the in-line read declines, though the site's
    one-entry cache hits 98% of the time in the helper; and class
    constants (`Strength.REQUIRED`: a global read's 37 instructions, then
    69 in `h_attr_stack`'s class memo).
  - The first 50 iterations cost 17.5 ms over steady state. With compiles
    synchronous the run retires 1,121 million instructions, of which
    code generation is 106 million (the worker's, natively), lowering
    about 33 million and tier-2 attempts 25 million: 2,250 instructions
    of code generation an IR instruction, spread over simplification,
    liveness, the generator's own loop and 35,000 reallocations.
- **A whole-program view of the same thing** (`context_managers`, a quick
  build): 5.6 times CPython's instruction-cache misses a call and 5.4
  times its data-cache misses, at similar branch misprediction rates. The
  code run at least 1,000 times a call covers 208 KB in 390 functions
  (compiled code about 30 KB of it), and no source line has more than
  2.4% of the data misses: they're reads of per-site records, code
  objects' side tables, counts and free lists.
- **The frame JIT's first-call page faults are heap growth, not churn.**
  `chaos`'s first call takes 1,955 page faults; 452 with the frame JIT
  off and 1,320 with its compiles synchronous. Neither a ten-second purge
  delay nor keeping large blocks in the arenas changes that, and the heap
  ends 2.7 MB larger for nine functions' 97 KB of code. The worker's
  forced collection when it goes idle is 400 of the faults, for 1 MB less
  resident. Handing each lowered function's tables back for the next
  lowering saved 95 faults and no instructions, and was dropped.
- **A fifth of an import is a code object's first use.** `import
  logging` retires 139 million instructions over start-up's 20 million
  (Linux, a quick build; CPython 3.13, whose `traceback` doesn't build
  dataclasses, retires 48 million over its 35). The profile is flat
  (the core loop 7%, then nothing above 2%), but two inclusive costs
  stand out: decoding the 966 bodies the import runs, 15,200 instructions
  each (570 a constant, 1,350 a name table), and building their VM
  extensions, 15,300 each (each constant made an object, each name
  hashed, then interned at 240 instructions). Names and string constants
  are decoded into the compiler's form and then made objects one code
  object at a time; a table of interned objects per module, indexed as
  the cache file indexes its identifiers, would do it once. Class
  creation is 40% inclusive (441 classes, with what their bodies and
  metaclasses run).
- **Tried and dropped: an in-line field read at polymorphic sites.**
  Reading the class version and position from the site's cache as the
  code runs (the helper for anything else) took `deltablue`'s helper
  calls from 33,000 to 3,700 an iteration, but the in-line read is itself
  about 43 instructions (nine guards and a counted copy), so the program
  retired 3.3% fewer instructions at equal inlining and, at the default
  budget, 4.5% more: the larger IR put twelve more callees over the
  inlining budget. What a field read needs first is fewer guards (one
  word on the instance that says "split, over the class's names,
  unborrowed, no `__dict__` published" in place of five loads).

- **The gap is spread thin.** A direct call costs about 480 instructions,
  a core-loop call and return about 400, generator creation and teardown
  about 1,200, a dict subscript from compiled code about 200, a young
  collection about 2,000 per object. Line-level profiles of each show no
  single cost: 60 or more steps of 1 to 10 instructions each (field
  writes, flag checks, reference counts, pool and list bookkeeping). Each
  local fix is worth 1% to 5% on a few workloads, well under 1% on the
  geomean.
- **What would move the geomean is a different execution core**: frames
  allocated on a per-thread stack and linked to their callers (no pending
  list, no pools, no separate native `State`), one activation record that
  the interpreter, the frame JIT and generators all share, and a JIT that
  inlines small callees and reads attributes by shape. That's a rewrite of
  `quiet_run`, the core loop's switch, `frame_jit`'s calling convention,
  generators and frame objects, not an incremental change.
- **Tried and dropped**: compiling `DELETE_ATTR` natively (it lets
  `contextlib`'s `__enter__` compile, but the compiled `next(self.gen)`
  costs more than the interpreter's); the single-pass register allocator
  for lean bodies (peak memory 1.6 to 4.6 MiB lower, warm time 3% to 20%
  higher).
- **Memory.** WeavePy's peak RSS is 1.71 times CPython's (PGO). Three
  causes, measured on `tomllib_loads` with an allocation profiler and
  `task_info`:
  - **The frame JIT's compile peak.** The largest single compile's
    working memory, about 1.2 KB per IR instruction (Cranelift's register
    allocator and VCode), adds 4 to 7 MB to the heap peak; the JIT's
    retained data is small (about 230 KB of code). PR #91 bounds it for
    large bodies; bodies of 1,200 to 2,400 IR instructions still set the
    peak.
  - **The binary's touched pages.** 8.3 to 9.9 MiB file-backed against
    CPython's 6.0 to 6.3: a run touches about 8 MiB of the binary's 25 MB
    of code, scattered, since the macOS linker ignores LLVM's hot and cold
    sections. With tier 2 off, start-up touches 2.4 MiB fewer of them.
  - **Code objects.** About 2,100 code objects load for `tomllib_loads`
    (376 bytes each plus their vectors and strings, about 2 to 2.5 MiB);
    most nested functions never run.

  The code generator's warm-up thread costs only about 0.1 MB.
- **The call protocol, measured again.** Frame-JIT direct calls are 85% to
  95% of all calls in the call-heavy workloads (`go` 540,000 per run).
  After stage 2 a direct call still retires about 416 instructions in its
  helpers, spread thinly (19 building the callee's `State`, 20 in the entry
  helper's prologue and epilogue, about 30 of admission checks, about 80 of
  reference counts and moves). Tier 2 already makes native calls at about
  100 instructions with frameless activations; stage 3 (compiled code
  guarding, binding and entering a warm callee in line) is the remaining
  structural step. The frameless leaf paths cost 490 (pure) to 1,040
  (effect) instructions a call, no less than an activation, but turning
  them off costs 1.25 to 1.7 times as much where native code calls them
  (`sorted`'s keys, `oo_patterns`), so they stay until such calls are
  cheap.
- **The worst workloads are dominated by their own library paths**, not
  calls: in `closures_decorators` the native `functools.lru_cache` is 17%
  of the instructions; decorator wrappers' `f(*args, **kwargs)` costs 5.2
  times CPython's and `functools.partial` 6.2 times.
- **Tried and dropped: a linker order file.** Ordering the binary's
  functions by how many training programs run them (start-up code first)
  cut file-backed pages by 0.4 to 0.6 MiB and left warm time unchanged
  (0.997), less than a simulation predicted (1.4 MiB), since the kernel
  reads file pages in clusters and the 20 MB of constants don't move. Not
  worth a second training pass in the PGO build. Ordering by total
  profile counts made it worse (large hot functions first).

- **Layout doesn't fix the instruction-cache misses** (PGO builds, November
  4). Hot-cold splitting (`-Cllvm-args=-hot-cold-split=true`) on top of the
  profile measured 0.994 of the plain PGO build's warm time, inside this
  machine's noise, and left the resident code pages where they were (7.1 MB
  after importing a dozen common modules, against CPython's 4.7 MB). Putting
  the functions a sampling profile of all 33 workloads found hot ahead of the
  start-up order took the resident pages to 7.5 MB. Building the core loop's
  two copies (`leaf_core::<true>` and `<false>`) as one cut `exceptions`'s
  simulated misses by 2%. The misses aren't in a few functions that layout
  could pack: `deepcopy` retires the same instructions as CPython 3.13 (58.0
  million a call against 59.8 million) but takes 4.3 times the misses (3.34
  million against 0.77 million) and 3.2 times the data-cache misses, spread
  over about 200 helpers at 0.2% to 0.5% each. Each call walks that many
  distinct functions, each with its own prologue and specialized code, so the
  lever is fewer distinct paths, not where they sit. Nor is it code size alone:
  a release build at `opt-level = "s"` (14% less text, 0.6 MB fewer resident
  code pages) ran 1.076 times the `opt-level = 3` build's warm time, slower on
  nearly every workload.

- **RFC 0078 stage 3 was measured and dropped.** A lane for a warm site's
  callee (`h_call_warm`, positional arguments, no defaults or cells) costs
  447 instructions a call against the general path's 455: removing
  branches buys nothing, since the cost is the work (guards 34, entry and
  decode 26, spills 23, binding 52, `State` 31, `direct_done` 33,
  moves and reference counts about 120, locals 42, `strong_word` 25). A
  full compiled entry would leave about 330 (roughly 2% on `go`) for 150
  to 200 more IR instructions at every call site, and wouldn't reach lean
  bodies' calls (267,000 per `go` call) or recursive ones (150,000).
- **What a direct call costs on records.** A call and return of a one-argument
  function costs about 210 instructions over the same statements in line
  (CPython about 165), against about 540 before; `fib` 315 a call (CPython
  481). What's left, roughly: the entry helper 70 (guards 25, argument moves,
  the frame's handles and the call's notes), the return helper 50 plus 8 a
  local, the callee's prologue and epilogue 18, and the calling code's moves
  and spills about 40. CPython moves a call's arguments into the new frame too,
  so arguments in place wouldn't reach its layout: they'd save 4 instructions
  an argument, and a contiguous stack for locals needs every path that grows or
  takes a frame's vectors to change. It wasn't built. A call that registers
  costs far more, and each registers its whole chain of callers: an instruction
  native code leaves to the core loop does that (`Rect.__init__`'s polymorphic
  attribute stores, `DictUpdate`, `PushExcInfo`), as does a
  generator drained for a spread (`deepcopy`'s `callable(*args)`, with the
  callers it registers about 14% of its direct calls). `WEAVEPY_BURST_STATS` names the site of each registration.
- **Most of `deepcopy`'s gap isn't the call protocol.** Copying a small nested
  list cost 42,000 instructions against CPython's 27,200, and records took off
  only 2,000. Where the rest goes wasn't attributed.
- **Generators now resume lazily, as direct calls run.** A compiled
  generator body resumed from compiled code or the core loop (`for`,
  `next()`, `send()`, `yield from`, `await`, and a parked `yield from`
  chain's innermost generator) runs from its consumer's native code with
  its activation a record on the native stack, bound and pushed on the
  switch only if something needs the core loop's view; inlined
  `list`, `tuple`, `all` and `any` of a generator expression drain it in
  one fast step. A native caller's step of a compiled body (`enumerate`,
  `zip`, an asyncio task's step) now enters its native code from a switch
  made for it, without a stretch of the quiet loop. What remains is thin and
  flat: making, yielding once and exhausting a generator costs about 2,240
  instructions on Linux (CPython's about 1,130), of which creation is about
  750, the two resumes 800, compiled code 290 and teardown 420, each 30 or
  more steps of 5 to 60 instructions.
- **One allocation per generator wouldn't pay in instructions.** A
  short-lived generator's blocks are pooled, so its allocator cost is
  already near zero, and all of `async_tree`'s allocations are 5% of its
  instructions. A suspended generator's five blocks take 390 bytes (CPython's
  250), most of it the 16-byte `Object` slots and the frame's own fields, and
  the locals' `Rc` can't merge while frame objects and shells share it.
- **The collector's cost was its candidates' number, not its visit.** A
  young pass costs about 570 instructions per object (CPython's about 330),
  and `async_tree` spent no more instructions on it than CPython's collector
  does. Its survivors are a live task tree, which each pass scans and frees
  nothing of, so waiting longer after passes that find nothing removes the
  whole cost. Its peak RSS rose from 66 to 75 MB, but that's when the
  background compiles land against the tree's peak, not the objects: with
  the frame JIT off it's 70.7 against 69.6 MB, and with synchronous compiles
  75.7 against 74.3 MB.
- **Compiles are a third of `stdlib_utils`' and `logging_mix`' gap in
  `run.py`'s window.** The frame JIT emits 20 to 35 IR instructions per
  bytecode instruction and Cranelift spends about 11,000 host instructions
  per IR instruction. A single-pass allocator, lean lowering everywhere and
  other thresholds each trade warm time for cold.
- **Background compilation's costs.** It moves about two thirds of a
  compile (Cranelift's code generation) off the interpreter's thread; the
  lowering stays (a third). CPU time rises about 2%. A workload that compiled
  peaked about 2 MB higher, as the worker's free pages stayed resident on top
  of the interpreter's heap. Earlier attempts to collect that heap showed
  nothing because on macOS `MADV_FREE_REUSABLE` lowers the footprint but not
  the resident set, so no purge ever moved peak RSS there. See "Peak memory"
  below.
- **Memory on Linux.** mimalloc's arenas are backed by transparent huge
  pages there (`madvise` mode, the distributions' default), which is much
  of why Linux peak RSS is about 3.6 times CPython's (the CI's `startup`
  fixture peaks at 32 MiB). Memory mapped for one object isn't, so mapping
  large pages from the OS (PR #101's `arena_max_object_size`) made
  `deque_ops` take 6,000 page faults against 770 and run 20% slower; that
  setting now applies off Linux only. Turning THP off for the process
  (`PR_SET_THP_DISABLE`) takes `startup` to 20 MiB but brings the faults
  back (7,500 on `deque_ops`) and is inherited by child processes, so it
  isn't in. What is in: the first arena's first 16 MiB are mapped with
  `MADV_NOHUGEPAGE`, which only this mapping sees. Small programs stay lean and
  larger heaps get huge pages past that (`startup` 33 to about 25 MiB on the CI's
  Ubuntu runners, `deltablue` 64 to 38 MiB, `float_math` 2,598 faults against
  6,645 for a first arena without any), though Linux is still about 2.8 times
  CPython's at start-up against 0.9 on macOS.
- **Peak memory, where it goes.** The profiler (`--features alloc-profile`,
  now with `<file>.vm` and `<file>.classes`: the regions, and mimalloc's
  resident bytes by thread and size class, at the resident set's high-water
  mark) on `go`, before and after the memory work, in MB:

  | | Before | After | CPython |
  | --- | ---: | ---: | ---: |
  | Peak resident set | 24.5 | 20.8 | 14.5 |
  | File-backed (binary, shared libraries) | 9.3 | 9.8 | 6.3 |
  | Dirty (the footprint) | 15.1 | 11.0 | 8.2 |
  | mimalloc resident at the peak | 12.6 | 8.1 | |
  | Interpreter's live heap | 7.7 | 5.9 | |
  | Interpreter's free blocks in its pages | 1.9 | 1.0 | |
  | Background compiler's free pages | 3.1 | 0.1 | |
  | Other dirty (`__DATA`, thread stacks, JIT code, system `malloc`) | 2.5 | 2.4 | |

  ("Before" is the tree before this work and its frame-JIT rewrite, which
  halved the IR a compile takes.) Over the suite on a quick build, this work
  takes peak RSS from 1.578 to 1.423 times CPython's, on the tree with that
  rewrite, at 1.010 of the instructions.

  What changed it:
  - *Function bodies decode on first read.* A code object is a header and a
    body behind `Deref`; a cached module's nested bodies stay encoded until
    something reads them, and the code cache's mapping is read through a
    second mapping removed afterward. The harness's imports fell from 15.3 to
    13.6 MB (CPython 13.2), since most functions a module defines never run. A
    stub costs 160 bytes, down from 384 plus its vectors. `Deref`'s check is
    about three instructions at each of a few million reads a call of
    `coroutines` (1.7% there, 0.6% on the geomean).
  - *Compile memory has an arena of its own.* The worker and compiles on the
    interpreter's thread allocate there, the worker returns it to the OS after
    10 ms idle, and the interpreter's first arena declines the purges this
    forces. Forcing purges of the first arena as well, after every compile,
    made `stdlib_utils` 30% slower warm on Linux, as its free ranges faulted
    back in. Purged ranges are mapped over on macOS, the only way to take them
    out of the resident set at once.
  - *Smaller things.* Thread-local storage per thread fell from 53 to 18 KB
    (a hash memo and specialization statistics are allocated on first use),
    `tracing` isn't set up without `WEAVEPY_LOG`, and macOS's arenas purge
    after 50 ms instead of a second.

  What's left over CPython on `go` is about 3.5 MB of file-backed pages (the
  interpreter's touched code; JIT off barely lowers it) and 2.8 MB of
  dirty memory, about 0.8 MB of it the frame JIT's. mimalloc's options (retained
  pages, commit on demand, arena size, page map commit) don't move the peak.
  What remains of the heap is thin: `PyFunction` (216 bytes, about 1,300 to
  3,300 of them), code stubs, the VM's per-code extension (672 bytes), the
  type cache and the collector's tracked list are 100 to 300 KB each.
- **Tier-2 analyses keep the loops a plan can't compile** (this PR).
  Carving finds the loops tier 2 doesn't compile one re-analysis at a time,
  and each attempt on a code object (unseeded, seeded, with and without
  typed list accumulators, from each loop that asks) found the same ones
  again: `dataclasses._init_fn` was carved 58 times in one
  `class_creation` process, and half of the suite's 1,300 analysis passes
  were repeats. The plan reads the code and its globals, not the
  requesting activation, so its leading failures are the same for every
  attempt: the code's cache entry keeps them (`weavepy_jit::Carved`) and
  each analysis starts from there. A signature tier 2 doesn't compile is
  rejected before the loop forest is built. The suite's compile outcomes
  are unchanged, and the time in compile attempts is down by a fifth
  (`class_creation` 18.7 to 11.3 ms, traced). On callgrind those attempts
  were 40 of the 50 million instructions `class_creation`'s first call
  retires over a warm one.
- **Module and class bodies bind their names in the fast loop** (this
  PR). The core loop took `STORE_NAME` only to rebind a module-level name
  and `LOAD_NAME` only at module scope; a new name, and every name in a
  class body, ended the burst: one full step and a fresh entry each. A
  module-level `x = 1; y = x` pair took 2,900 instructions against
  CPython's 730 and takes 850; a class with two methods goes from 43,400
  to 39,200 (CPython 64,000). The leaf arms that make a function also hand
  the `STORE_NAME` after it back to the core loop now, a quarter off a
  `def` (3,970 to 2,880 instructions on a plain release build). The
  imports measured retire 3% fewer instructions in all. `itertools`, a Python module over native cores here, also
  stopped defining its nineteen pure-Python fallback classes when the
  native ones exist (1.3 ms to import, now 0.85).
- **Wall time trails instructions through instructions per cycle.** On a
  PGO build WeavePy retires fewer instructions than CPython on all but
  three workloads (`nqueens`, `sudoku`, `logging_mix`), yet takes longer on
  about ten. Whole runs, both interpreters, on a quiet machine:
  `class_creation` 0.78 of CPython's instructions at 0.74 instructions a
  cycle against 1.09; `async_tree` 0.93 at 1.46 against 1.98;
  `context_managers` 0.92 at 1.81 against 2.20; `deepcopy` 0.98 at 1.77
  against 1.98. `async_tree` also takes 46,000 page faults against 10,000.
  So what moves wall time on those is how much distinct code and data a
  unit of work touches, more than how many instructions it retires.
- **Footprint, not RSS, is the memory gap.** Peak RSS counts the binary's
  clean code pages, which the release above moves in and out at will;
  `/usr/bin/time -l`'s peak footprint counts what a process dirties. At
  `-c pass` WeavePy's is 3.6 MB against CPython's 5.0, but each import adds
  more: `import logging` 6.7 MB against 4.3, `import json` 2.2 against 1.3,
  `import decimal` (a Python module here) 3.0 against 0.6. After `import
  logging` the allocation profile (`WEAVEPY_ALLOC_PROFILE`) has 7.5 MB
  live: strings 11%, dict tables 13%, decoded code objects 16% and their
  VM extensions 5%, inline-cache tables 11%, functions 7%, types 5%, with
  no single owner above that. In the suite, though, most of the gap opens
  in the first call, and it's the baseline JIT's: when a benchmark's
  module is imported the footprints are close (`chaos` 6.7 MB against 6.5,
  `stdlib_utils` 9.4 against 8.3, `class_creation` 8.5 against 8.1), and
  the first call then adds 3.0, 2.6 and 5.4 MB where CPython's adds 0.0,
  0.1 and 1.2. With `WEAVEPY_FRAME_JIT=0` it adds 0.9, 0.8 and 3.5, and
  takes 690, 600 and 1,340 page faults instead of 2,200, 3,000 and 3,060.
  `chaos` compiles nine functions into 97 KB of machine code; the 2 MB is
  what compiling them passes through: 1.2 MB of heap that is gone again
  afterwards (0.7 MB of it the IR builder's instruction vectors, grown by
  doubling), 0.5 MB that stays (records and tables), and the rest pages
  the allocator and the worker thread touched once.
- **A soft page fault costs 2.3 microseconds here** (5,000 instructions,
  7,300 cycles, measured as the difference the release makes). A
  workload's first call takes 1,900 of them against CPython's 480 with no
  release at all (text first touched, a heap that grows 5.6 MB against
  1.9 in `class_creation`), about 3 ms of an 80 to 100 ms call. Warm calls
  take about as many as CPython's over the suite.
- **Imports cost about 1.4 times CPython's instructions**, hidden by a
  start-up that costs 0.6 of them. Module by module (`-X importtime`),
  the common set `collections, functools, re, os, json, typing,
  dataclasses, enum, logging, argparse, subprocess, pathlib` takes 72 ms
  of import time against 53: `_colorize` 11.3 against 5.2 (its
  dataclasses), `typing` 5.6 against 3.0, `ast` 2.7 against 0.5, `enum` 3.1
  against 1.8. A code object's first use costs about 30,000 instructions
  (decoding its body from the cache 15,000, building its constants and
  name tables 15,000), a fifth of `import logging`; a `def` cost 3,000
  instructions against 1,500 before the change above, and an annotated one
  still costs 11,400 against 3,900.
  Modules that are C in CPython and Python here add their own
  (`itertools`, `_collections`, `_stat`, `codecs`).
- **Tried and dropped in the memory work (November 11)**:
  - *Hot-cold splitting* (`-hot-cold-split`, with and without a threshold
    of 0 and eight parameters): 8,194 regions leave their functions, and
    the functions programs keep running shrink from 7.9 to 7.6 MB (6.9 with
    the aggressive settings), with peak RSS level or slightly up. The
    profile says 65% of the blocks in executed functions never ran, but
    they're small and scattered (a bounds check's panic, an error return),
    not regions worth a call.
  - *Releasing only the code after a hot group* in the order file, between
    two marker functions. Start-up and imports run plenty of the hot
    functions' code once too, so the group stayed 70% resident (5.6 of 7.8
    MB); releasing everything and letting the working set fault back does
    better (`go` 15.4 against 13.7 MB) and needs no layout.
  - *A last-in-first-out cache of small blocks in front of mimalloc*, owned
    by the interpreter's thread. A hit saves 1.7% to 2.9% of a workload's
    instructions over `mi_malloc` and `mi_free`, but the checks every
    allocation and release then make cost 3% to 4%, so the suite retired
    more with it (`comprehensions` 3.5%). mimalloc already extends a page's
    free list 4 KiB at a time, so a steady churn stays within a few
    kilobytes of a size class without it.
  - *A longer purge delay for every process* (1,000 ms against 50): warm
    time 0.994 and peak RSS 1.005 over the suite. It's now 500 ms, past 32
    MB only.
- **Tried and dropped again (November 4)**: allocating a code object's inline
  cache table only when one of its instructions asks for a cache a second
  time, so run-once code never allocates it (174 KB of `import re, json`'s 399
  KB of tables). Peak RSS fell 0.9% over the suite, but a site whose first
  write was the only one it ever made stayed empty for good: a leaf body's
  attribute site served afterward from its field slot left `oo_patterns`
  compiled generically (2% more instructions), and blocks that ran once before
  a compile counted as never run (`nqueens` 35% more until fixed).
- **Tried and dropped in the memory work**: delaying inline cache storage until
  a code object's second activation or a run of writes (0.8% less RSS, but
  `closures_decorators` 56% more instructions: compiles and leaf plans read
  what the caches hold when they're made); frame-JIT chunks of 1,200 IR
  instructions (2.7% less RSS, 1.1% more instructions, `unpack_sequence` 18%);
  a queue bound of one job and tier-2 compiles waiting for the worker (no
  change); mapping blocks of 128 KiB or more one by one (no change except
  `float_points`); LLVM's hot-cold splitting without a profile (the code
  barely changes); `MADV_RANDOM` on the binary (this macOS has no fault-around:
  a file-backed page in the resident set was touched).
- **Instructions per cycle isn't a placement problem.** Simulated L1 instruction
  misses fell to 0.67 of the round's baseline (`go` 0.22, `raytrace` 0.57,
  `deepcopy` 0.80), but through the other work in this round: fewer instructions
  and smaller code. A contiguous code arena near the binary's text left misses
  unchanged (it needs an RWX mapping and a vendored `cranelift-jit`, so it wasn't
  kept), though Cranelift does start each finalize on a fresh page. Near, direct
  helper calls didn't lower cycles on `go` or `oo_patterns`. Ordering the binary's
  hot functions first moved misses between -0.8% and +4%: the 8-way L1 is
  capacity-bound, as `context_managers` touches about 2,700 distinct lines per
  iteration against CPython's 1,100. Data-side misses are spread over calls,
  allocation and clones, with no single offender. Sinking a frame's address
  computations into the block that uses them saves 0.2% and wasn't taken.
- **Tried and dropped in PR #102**: tier-2 compiles in the background
  (while a constructor's compile was pending, interpreted constructors
  built instances in another shape and the compiled loop side-exited on
  them: `float_points` 25% to 35% slower); decoding instructions lazily
  from the mapped code cache (0.6 MB less heap, 0.5 MB more file pages,
  0.9% more instructions); a lower frame-JIT threshold (`class_creation`
  8% slower cold, 6.5 MB more memory); resuming `yield from` chains of any
  depth level by level (O(depth) work a value: `generators_tree` 4.4
  times CPython's).
- **Tried and dropped in PR #101**: instance values in the instance's own
  allocation (the object-heavy workloads hold 300 to 650 live instances at
  their peak); mimalloc v2 (mixed, instructions up); opt-level `s` for
  Cranelift (compiles 4% to 7% slower); an indexed young set for
  generators (below noise).

## Next

What PR #112's breakdowns left (instructions against CPython, quick
builds, synchronous compiles):

- `typing` subscripts (`typing.List[int]` 6.1, `Optional[str]` 5.8): the
  native subscript calls `_tp_cache`'s Python wrapper, which forwards
  `*args, **kwds` to the `lru_cache`, through the nested native-to-Python
  entry.
- `email`'s header parsing (setting one header 3.0) and `configparser`
  (`write` 2.8, `read_string` 2.0): flat profiles of interpreted library
  code, the core loop's call and return about 1,000 instructions a call.
- The remaining builtins called through the generic path, ranked by the
  battery's "generic call" counts: `getattr` misses (an `AttributeError`
  raised and caught), `str.join` and `list.extend` over generators,
  `next` of a generator, `print` with keywords, `StringIO.write`,
  `setattr` on plain instances, `len` and `hash` through Python methods.
- A raise caught in its caller (2.2) and three frames up (2.4).
- Thread start and join (4.6 times CPython's instructions): each thread
  zeroes and later drops a 4,096-entry type cache (128 KB) and tier 2
  analyzes again what another thread compiled. And code that runs while a
  second thread is alive still costs about 15% more than with one: the
  frame JIT's in-line reference-count updates go to helpers when counts
  are shared (the code generator has no atomic instructions), and cell
  borrows take the locked path.
- Keyword calls of a function with keyword-only parameters in a tier-2
  loop: tier 2's static binding requires `kwonly_count == 0`, so `f(i,
  c=4)` goes through its dynamic keyword helper (1,240 instructions
  against CPython's 1,060), where the frame JIT alone inlines the call in
  330.
- Exceptions raised in a callee (2.1 times CPython's instructions) and in
  the same frame (1.6): about 40 layered helpers of 50 to 300 instructions
  each (normalization, the instance, its traceback, frame shells for the
  traceback, the handler search per frame), no single one dominant.
- Generators: a resume through `gen_native_next` is about 300
  instructions, `lazy_gen_resume` (a body that calls) about 360, and
  creating one about 1,000, against CPython's 150 or so a resume (`for x
  in gen` 1.63, `all(f(x) for x in xs)` 1.40, a generator created and
  drained 1.94). Plan item 2.
- `decimal`: each operation finds the current context through the
  `contextvars` mapping and the context's fields, about 390 instructions
  of a multiplication's 1,600 (CPython 1,100).
- `dataclasses.asdict` (2.3) and `replace` (2.3), `IntFlag` `|` (1.7),
  a dataclass `repr` (1.9): flat profiles of interpreted library code.
- The frame JIT's generic call helper, `h_call` (about 250 to 300
  instructions before the callee runs: a chain of shape checks for
  `lru_cache` wrappers, `__call__`, `__reduce_ex__`, leaf builtins, then
  the general path), which an instance with a native `__call__`
  (`operator.itemgetter` 1.6), a builtin with keywords and
  `functools.partial` (1.8) all take. A call site that remembered its
  callee's shape could skip to it.
- `pickle.dumps` of a small dict (1.8): every call re-verifies about 13
  module functions the engine depends on (their code and defaults); a
  global epoch bumped by `__code__`, `__defaults__` and `__kwdefaults__`
  assignments would let it check a stamp instead.
- `string.Template.substitute` (1.9), `itertools.groupby` (1.8),
  `urllib.parse.quote` (1.6), `bisect.insort` (1.6), `random.randint`
  (1.7): Python-level library code over callbacks.
- Tier 2's method calls on built-in values it can't type: the counting
  idiom `d[k] = d.get(k, 0) + 1` runs 1.9 times CPython's instructions in
  tier 2 against 0.94 in the frame JIT alone, because tier 2 reads
  `d.get` dynamically, builds a bound method every iteration and calls it
  through its dynamic helper. A typed `DictGet` with a default (the
  analyzer already lowers `d[k]` on a dict lane) would close it.
- Two-argument `super(C, obj)` used other than for an immediate attribute
  read (5.95), and `super(...).__class__` (7.8).

What the everyday battery points at (`tools/pybench/everyday.py`; see
"What the measurements say"):

- A lean entry for a call from native code into Python (see "What the
  measurements say"): a callee with native code bound and run as a
  compiled caller's direct call binds and runs it, for
  `list.__contains__` and the other element comparisons, key functions,
  `map` and `filter`, hashing, and tier 2's generic operations. It is
  about 1,500 instructions a call today against 300.
- Tier 2 leaving a loop to the frame JIT when the loop's work is on
  instances (or calling comparison and operator methods directly, as
  the frame JIT does).
- `enum`: `Color(1)` (4,660 instructions against 2,670: the metaclass's
  `__call__` and `__new__`'s value lookup) and flag arithmetic (13,300
  against 7,700).
- `dataclasses.asdict` and `replace`, which need the pieces rather than
  a path: class-attribute lookups by name (`hasattr(cls, name)`,
  `getattr(obj, name)` with a computed name), global reads in compiled
  code, comprehensions.
- `__setattr__` hooks and `object.__setattr__(self, name, value)`, which
  a frozen dataclass's `__init__` calls once a field: the store-side twin
  of the attribute-read hooks. A `threading.local` store from compiled
  code is the same gap (2,260 instructions against 960: it leaves for
  the core loop).
- Builtin methods a Python class holds (`SimpleQueue.put` and `get`: 3,040
  instructions a pair against 900): the method load and the call take
  the general dispatch. And a `threading.local`'s creation (28,900
  against 3,900), thread start and join.
- `getattr(obj, name)` of a property, two-argument `super()`,
  `issubclass` against an ABC, a property through `super()`.
- `f.read(n)` in a loop (1.6 times CPython after this PR dropped an
  `fcntl` per read: the bytes are still read into a vector and copied
  into the `bytes` object) and large single writes, which go through the
  write buffer instead of past it; `os.stat` and `os.path.exists`.
- Block reads off Unix: the read-ahead's fill asks a descriptor for a
  block only under `cfg(unix)`, so a line read on Windows still takes a
  byte per read (as it did everywhere before this PR). The generic fill
  can ask a disk file for a block the same way; it needs a Windows
  machine to test on.
- `bytes` `%` formatting; `dict(zip(a, b))`; `*args` forwarding.
- Exceptions raised in a callee and caught in its caller (12,400
  instructions against 6,800 for `os.environ[missing]`), which `argparse`
  does 25 to 50 times a parse.
- Then the library cases the battery ranks next, each of which needs its
  own breakdown: `inspect` and `typing`, `email`, `configparser`,
  `datetime` (`strptime`, `strftime`, `astimezone`), `pathlib`,
  `argparse`, `uuid`, `weakref`.

What the single-operation battery points at (see "What the measurements
say"), in the order the gaps would close the most:

- A class whose metaclass defines `__call__` in Python (`Color(1)`):
  4,660 instructions against 2,670.
- Small tuples: an allocation written in place and a release that
  doesn't go through the nested-release trashcan when every element is a
  scalar or shared; `zip` and `enumerate` reusing their result tuple
  when the loop has dropped it, as CPython's do.
- `zip`'s per-element iterator steps (about 450 instructions against
  `enumerate`'s 135).
- `dict.copy` and `dict.update`: a copy of a dict whose values can't be
  part of a cycle needn't scan them again, and the entries' releases
  could run as one loop.
- Calls with `*args` and `**kwargs` (wrappers and decorators): the call
  site's gate cascade (`h_call_site` 336 instructions) and the argument
  tuple.
- Tier 2's generic `for`: tuple and list iterators stepped in the
  helper's first lines.
- The heap's peak when a large one is rebuilt (`async_tree`: 40 or 49 MB
  by the build): either the allocator reuses a freed range ahead of a
  fresh one while its purge is pending, or the long purge delay applies
  only once a range has been reused.
- The locked instructions that remain: a function's name is a
  `std::sync::Arc<str>` cloned at every `def` (`closures_decorators`
  150,000 a call), a closure's cells sit in a `OnceLock`, and
  `threading`'s locks take two a call where CPython's take one.

What the `deltablue` measurements above point at, ahead of the list below:

- Compiled code that is smaller and does less per operation: a field
  read's guards in one compare, class constants and module globals read
  in line as borrowed values (a global is 37 instructions through its
  helper in an inlined body), and inlining by how hot a call site is
  rather than by size alone, so that a constructor's tree isn't lowered
  into every subclass's `__init__`.
- Tier 2's compiles of loop-free callees wait for a native caller: 26 of
  `deltablue`'s and most of `class_creation`'s 128 attempts are methods
  compiled in case a tier-2 loop calls them, in programs with no such
  loop. (A caller's analysis would have to ask for the callee and try
  again, since it types a call from the callee's compiled return lane.)
- A tighter steady group for the early release: 4.2 MB of its 7.8 MB is
  resident when a program's imports end, since it's the union of what
  33 programs keep running and start-up runs much of it too. Profiles
  dumped at the end of the imports would tell what only start-up and
  imports run from what a program goes on running.

Two items the November 12 measurements put ahead of the list below:

- Footprint (1.29 of CPython's). First what a baseline compile passes
  through, about 2 MB a process and 1,500 to 2,400 page faults in the
  first call: IR vectors sized for the function instead of grown by
  doubling, a smaller IR instruction, scratch kept between compiles
  rather than faulted in again, and less set-up per compile. Then what an
  import leaves behind: code objects (8-byte instructions, a line and a
  column table per body, a constants vector and its object twin),
  inline-cache tables allocated at first miss for code that runs once, and
  strings held both as compiler names and as interned objects.
- The import path: a code object's first use (30,000 instructions),
  `def` (twice CPython's instructions, three times with annotations) and
  the modules that are Python here and C there. `_colorize`'s dataclasses
  are 6 ms of every program that imports `traceback`. An annotated `def`
  retires 8,150 instructions where a plain one retires 2,000: attaching
  `__annotate__` builds the function's attribute dict (three seeded
  entries and two interned names) and renaming the annotate function
  builds a second one, so a field for it, and a name computed when it's
  read, would take about half of that and 300 bytes a function.
- Much of the footprint is representation: a dict entry is 40 bytes
  against CPython's 24 (16-byte values), and a code object's strings live
  twice, as the compiler's constants and names and as the VM's objects.

1. Exceptions, which explain most of `exceptions`, `context_managers` and
   `collections_mix` (140,000, 80,000 and 20,000 raises a call). A raise
   caught in its own frame costs 2,377 instructions against CPython 3.13's
   1,407, spread over a dozen helpers (`handle_exception_with` about 270,
   the exception-info ops through `h_container` about 260, building the
   instance about 300). A raise out of a compiled callee costs 6,431 against
   2,536: the caller switches to the callee rather than calling it directly,
   so the raise unwinds through the core loop and the caller's handler runs
   interpreted. That case now unwinds where the call helper sees the raise
   and the caller's compiled code catches it (6,049 instructions); the
   suite's raises come from inside handlers, whose cleanup covers them, so
   they still take the long way. But instructions aren't where most of the
   time goes: against CPython, `exceptions` retires 1.19 times the
   instructions, `context_managers` 1.29 and `deepcopy` 1.23, yet each takes
   about twice the time. Cachegrind (32 KB 8-way L1i) puts `exceptions` at a
   7.99% instruction-cache miss rate against CPython's 3.12% (239 million
   misses against 77 million), spread over hundreds of functions (the core
   loop's `quiet_run` and `leaf_burst`, `handle_exception_with`, compiled
   code, `Object`'s drop glue, `h_call`); the data cache misses 3.2% against
   1.2%. Footprint, through layout (a profile-guided hot/cold split) and
   fewer distinct paths for the same operation, is the larger lever.
2. `async_tree` and `context_managers`, the two worst workloads: mostly general
   calls, attribute stores and asyncio's own loop now, not generator mechanics.
   Exits that register a call and its whole chain of callers (`Rect.__init__`'s
   polymorphic stores, `DictUpdate`, `PushExcInfo`) want helper fallbacks.
3. Cold time: the lowering left on the interpreter's thread (a third of a
   compile) and the time a body runs interpreted before its code is
   ready; a much cheaper baseline compiler or compiled code kept across
   processes.
4. Peak memory: the file-backed pages (3.5 MB over CPython's: the
   interpreter's code is spread over many large functions, so hot-cold
   splitting with a profile is the next thing to try), and dropping a body
   again when its code stopped running (bodies, VM extensions and inline
   caches of code run at import are about 2 MB).
5. Builtins take keywords as `&[(String, Object)]`, so every keyword call
   of one allocates a `String` per keyword; a calling convention over the
   names tuple would remove it.
6. Tier 2 holds an object that already has weak references, read through
   an attribute, until its activation exits.
7. In-line reference counts in compiled code, now a compare, a flag test and an
   `inc` (the compile-cost rewrite took them out of line, and a count is about
   1.5% of the suite in `h_clone`), and freelists, which weren't reached.
8. The code cache has no checksum: a damaged artifact that still decodes gives
   wrong names or errors until it's replaced, and a function body that doesn't
   decode fails its run (the cache is then discarded). Reading every page to
   check one works against decoding bodies lazily.
9. Smaller gaps measured and left: `enum.Enum("E", "A B C")` takes 200 us
   (CPython 63 us), with no single cause (`EnumType.__prepare__` 11.5 us
   against 2.0, `EnumDict()` 1.4 us against 0.3, a dict subclass's
   `super().__init__()` 0.8 us against 0.1); `hash()` of a builtin function
   190 ns against 55; and an operand loaded from a global loses the in-line
   paths a local gets (`d[i] = i` 56 ns against 20). An in-line
   `LOAD_GLOBAL` hit path cost as many instructions as `h_global` and made
   the suite 1.4% slower through code size.
10. Divergences from CPython found and left: a tuple or list dropped outside the
   tuple freelist releases its items forward (CPython's go in reverse), as do
   operands of some native calls (`D("a") == D("b")`); closing a generator while
   its frame object is held unwinds its stack at once; an instance holding only
   scalars doesn't count toward a collection.
11. Calls from native code into Python are the widest remaining gap in
   everyday operations: a dict lookup keyed by an instance with a Python
   `__hash__` costs 341 ns against CPython's 60 (3,590 instructions, through
   `specialized_binary_subscr`, the reentrant probe and `pure_leaf_call`),
   `if x:` with a Python `__bool__` 286 against 54, `hash(x)` of a frozen
   dataclass 4,048 instructions against 1,736 (its `__hash__` runs in a nested
   interpreter: `call_python_bound`, `run_frame_lean`, `quiet_run`), an enum
   member's `.value` 336 ns against 132 (two inline calls, `__get__` then
   `fget`), and a `__getattr__` miss 375 against 107. Compiled code calling
   the same method directly takes 8.6 ns (CPython 29), so the cost is the
   protocol, not the call.
12. Tier 2 takes small loops that compiled callers then can't call
   directly. A function whose only loop is a filtered comprehension
   (`[x for x in s.split("/") if x]`, `pathlib`'s `_parse_path`) never gets a
   frame-JIT body: its callers' declines count heat only for leaves, call
   heat defers code with a loop to tier 2, and a callee tier 2 compiled is
   declined anyway. Each call then goes out to the core loop and the general
   frame run into tier 2: 11,100 instructions a call against CPython's
   2,700, and 4,500 with tier 2 off (`WEAVEPY_TIER2=0`). Tier 2 still pays
   for itself (off, the suite runs 1.051 times as long: `scimark` 1.59,
   `tomllib_loads` 1.43, `deepcopy` 1.25). Counting every declined call and
   letting compiled callers call such code directly halved those calls but
   was neutral on the suite (1.003; `raytrace` retired 10% more
   instructions, as loops tier 2 runs better moved to the frame JIT): the
   choice wants a loop's iterations per entry, which nothing records yet.
13. Smaller gaps measured and left: `import decimal` costs 83 million
   instructions against 14 (CPython's `_decimal` is C; ours executes a
   6,700-line module), `cProfile` runs about 90 times slower than CPython's
   (38 us an event), a bound method read without a call 153 ns against 61,
   `SimpleNamespace` attributes 128 against 45, and `Enum("E", "A B C")` 2.1
   times CPython's instructions.
14. `del obj.attr` takes the instance off its class's shared attribute names:
   the instance gets a private copy of them (`SplitValues::remove_str`), and
   every compiled or cached read of it misses from then on. CPython leaves
   the value's place empty and keeps the shared keys. Doing that here means
   every reader of split values, the JITs' in-line loads among them, treating
   an `Unbound` value as absent.
15. Memory, by subsystem. After `import re, json` the live heap is 2.2 MB
   above start-up, against CPython's whole 1.8 MB rise in RSS; the rest of
   ours is touched code pages. The largest heap parts: the VM's per-code
   extension (about 700 bytes for each code object that runs, plus its
   constants and names as objects, so string constants are held twice), code
   stubs and decoding (550 KB), inline cache tables (340 KB, 16 bytes an
   instruction of any code that runs, module bodies included), function
   objects (270 KB) and type objects (220 KB). The per-instance costs are
   larger than CPython's too: an empty instance takes 129 bytes (81), one
   with five attributes 224 (about 113), an empty list 112 (64) and an empty
   dict 159 (64); the collector's side tables cost a tracked list or dict
   about 64 bytes, where CPython's header is 16.

## Measurement notes

- Start-up timings of two binaries differ by up to 8% for reasons that
  aren't in them. The same PGO binary read 21.5 ms for `-c pass` in one
  interleaved run and 19.7 ms two hours later, while the binary beside
  it went from 19.6 to 21.6 across a later pair of runs; a build's
  instruction count for the same start-up didn't move. Non-PGO builds
  of the commits in between were flat (75.3 M to 75.6 M instructions,
  cycles within 1.5%). Compare start-up by instructions and cycles
  (`/usr/bin/time -l`, least of fifteen runs), and treat a wall-clock
  gap under 10% between two binaries as unmeasured.
- A regression sweep of the everyday battery runs each case with
  `WEAVEPY_FRAME_JIT_SYNC=1` and compares raw instruction totals between
  two builds. With the background compiler on, the moment a compile
  lands moves a case by 5% between builds that are identical with it
  synchronous.
- Instruction counts (`/usr/bin/time -l`, or callgrind in the `wp-cg:latest`
  container) guide the work; wall time on a PGO build decides it. Pin
  `PYTHONHASHSEED=0` and unset `PYTHONDONTWRITEBYTECODE` for whole-process
  timings.
- Callgrind counts each iteration of `rep stos` as an instruction, so it
  overstates `memset` (zlib's state setup in `bytes_codecs`), and it shifts
  the JIT's time-budgeted compiles into later calls (`stdlib_utils`,
  `logging_mix` show compilation in steady state there, but not on macOS).
