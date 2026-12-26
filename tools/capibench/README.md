# C extension cases

About 150 operations that end in a C extension, to find the ones that cost
WeavePy much more than CPython:

- `arrays.c` is a small stand-in for an array library: an array type with
  sequence, mapping, and number slots, a scalar type over `float`, and a
  callable like a ufunc.
- `methods.c` has a class and functions as Cython writes them.
- `functions.c` calls one C API function at a time in a loop in C.
- `cases.py` runs the cases, `build.sh` compiles the extensions against the
  vendored CPython 3.14 headers, and `run.py` compares two interpreters.

```sh
python3 tools/capibench/run.py --weavepy target/release/weavepy
python3 tools/capibench/run.py --weavepy NEW --base OLD --filter dict
```

For instruction counts, run one case at two sizes under
`valgrind --tool=callgrind` and divide the difference:
`BIN tools/capibench/cases.py target/capibench getitem 6000`.
