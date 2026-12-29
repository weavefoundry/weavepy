//! Integration test: calls between Python and an extension.
//!
//! `build.rs` compiles `tests/capi_ext/_calls.c` against the vendored stock
//! CPython 3.14 headers. The drivers here run each call in a loop, so that
//! the compiled paths take it too, and check what those must not change: the
//! results, the errors, and when a value is released. Every one of them
//! passes on CPython 3.14 with the same extension.
//!
//! One interpreter runs them all: a static type like the extension's stays
//! bound to the first interpreter that loads it.
//!
//! Skipped (passes) when the build host has no C compiler.

use std::path::PathBuf;

use weavepy::{run_source_with_options, InterpreterFlags, RunOptions};

const PRELUDE: &str = "
import weakref
import _calls as m

Vec = m.Vec

def raised(f, *args, **kwargs):
    try:
        f(*args, **kwargs)
    except Exception as e:
        return type(e).__name__
    return None

class Noted:
    dead = 0
    def __del__(self):
        Noted.dead += 1
";

const EVERY_CALLING_CONVENTION: &str = "
def loop(n):
    o = object()
    for i in range(n):
        assert m.noargs() is None
        assert m.one(o) is o
        assert m.fast(1, 2, o) is o
        assert m.fast(*range(12)) == 11
        assert m.varargs(i, o) is o
        assert m.keywords(i, b=o) == (i, o)
        assert m.keywords(i) == (i, None)
        assert m.call(lambda a, b: a - b, i, 1) == i - 1
        assert m.len([1, 2]) == \"the extension's len\"
loop(400)
for _ in range(300):
    assert raised(m.noargs, 1) == raised(m.one) == raised(m.one, 1, 2) == 'TypeError'
    assert raised(m.varargs, 1) == raised(m.keywords, 1, c=2) == 'TypeError'
    assert raised(m.call, int, 'x') == 'ValueError'
assert m.one.__name__ == 'one' and m.len.__name__ == 'len'
";

const A_TYPE_WITH_C_SLOTS: &str = "
def loop(n):
    v, w = Vec(1.0, 2.0), Vec(3.0, 4.0)
    for i in range(n):
        s = v + w
        assert (s.x, s.y, s.sum) == (4.0, 6.0, 10.0)
        assert (-v).x == -1.0 and float(w) == 3.0 and len(v) == 2
        assert v[1] == 2.0 and v.dot(w) == 11.0 and v.norm() == 5.0
        assert v < w and v != w and v == Vec(1, 9) and hash(v) == 2
        assert bool(v) and not Vec() and v(i, 2) == (i, 2)
        assert list(v) == [1000, 1001] and sum(v) == 2001
        s[0] = i
        assert s.x == i
        s.tag = i
        assert s.tag == i
loop(400)
v = Vec(1.0, 2.0)
for _ in range(300):
    assert raised(lambda: v[5]) == 'IndexError'
    assert raised(lambda: v + 1) == raised(lambda: 1 + v) == 'TypeError'
    assert raised(lambda: ~v) == raised(lambda: v < 1) == 'TypeError'
    assert raised(Vec, 'a') == raised(Vec, 1, 2, 3) == raised(Vec, z=1) == 'TypeError'
    assert v != 1
";

/// A method or a slot reads the receiver's fields unasked, so another type's
/// instance has to be turned away first.
const A_RECEIVER_OF_ANOTHER_TYPE: &str = "
v = Vec(1.0, 2.0)
class Sub(Vec):
    pass
for _ in range(300):
    for f in Vec.norm, Vec.__len__, Vec.__neg__, Vec.__hash__, Vec.__iter__:
        assert raised(f, 5) == raised(f, object()) == raised(f) == 'TypeError'
    assert raised(Vec.dot, 5, v) == raised(Vec.__getitem__, 'ab', 0) == 'TypeError'
    assert Vec.norm(Sub(3.0, 4.0)) == 25.0 and Vec.__len__(v) == 2
";

const A_PYTHON_SUBCLASS_OVERRIDES_SLOTS: &str = "
class Sub(Vec):
    def __add__(self, other):
        return 'Sub.add'
    def __radd__(self, other):
        return 'Sub.radd'
    def __len__(self):
        return 0
    def __getitem__(self, key):
        return key
class Made(Vec):
    def __new__(cls, *args):
        return super().__new__(cls)
    def __init__(self, a, b, c=0):
        super().__init__(b, a)
        self.c = c
class Other(Vec):
    def __new__(cls, *args):
        return 5
class Right:
    def __radd__(self, other):
        return 'Right.radd'
def loop(n):
    v, s = Vec(1.0, 2.0), Sub(1.0, 2.0)
    for i in range(n):
        assert s + v == 'Sub.add' and v + s == 'Sub.radd'
        assert v + Right() == 'Right.radd'
        assert len(s) == 0 and s[9] == 9 and s.norm() == 5.0
        x = Made(1, 2, i)
        assert (x.x, x.y, x.c) == (2.0, 1.0, i)
        assert Other(1) == 5
loop(300)
";

/// C reads a list or a dictionary from a copy in its own layout, which is
/// kept from one call to the next.
const CONTAINERS_THAT_CHANGE_BETWEEN_CALLS: &str = "
xs = [float(i) for i in range(20)]
for i in range(600):
    k = i % 7
    if k == 0: xs.append(i * 0.5)
    elif k == 1: xs[i % len(xs)] = -1.5
    elif k == 2: xs.reverse()
    elif k == 3: del xs[:1]
    elif k == 4: xs[:0] = [3.0, 4.0]
    elif k == 5: xs.sort()
    else: xs.pop()
    assert m.sum_items(xs) == sum(xs)
    assert m.length(xs) == len(xs)
d = {i: i for i in range(20)}
for i in range(600):
    k = i % 5
    if k == 0: d[i % 31] = i
    elif k == 1: d.pop(i % 31, None)
    elif k == 2: d['s%d' % (i % 9)] = i
    elif k == 3 and i % 31 in d: m.dict_del(d, i % 31)
    elif len(d) > 40: d.clear()
    assert m.dict_sum(d) == sum(d.values())
    assert m.dict_get(d, i % 31) == d.get(i % 31)
me = [1]
me.append(me)
for _ in range(5):
    assert m.length(me) == 2 and me[1] is me
";

/// A value that only a call refers to is gone when the call is over, and
/// one that C kept a reference to isn't.
const VALUES_ARE_RELEASED_WITH_THEIR_LAST_REFERENCE: &str = "
def released(f):
    n = Noted.dead
    f()
    return Noted.dead - n
def container(make, use):
    def f():
        c = make()
        for _ in range(6):
            use(c)
    return f
for _ in range(100):
    assert released(lambda: m.one(Noted())) == 1
    assert released(lambda: m.fast(Noted(), Noted())) == 2
    assert released(lambda: m.varargs(Noted(), 1)) == 1
    assert released(lambda: m.keywords(Noted(), b=Noted())) == 2
    assert released(lambda: m.one((Noted(), [Noted()]))) == 2
    assert released(container(lambda: [Noted(), 1], m.length)) == 1
    assert released(container(lambda: {1: Noted()}, lambda d: m.dict_get(d, 1))) == 1
    d = {1: Noted(), 2: 3}
    m.dict_get(d, 1)
    assert released(lambda: m.dict_del(d, 1)) == 1
    v = Vec()
    v.tag = Noted()
    def replace():
        v.tag = None
    assert released(replace) == 1
class Sub(Vec):
    def __del__(self):
        Noted.dead += 1
def kept(make, keep):
    o = make()
    keep(o)
    r = weakref.ref(o)
    n = Noted.dead
    del o
    assert Noted.dead == n and r() is not None
    o = m.take()
    assert o is r()
    del o
    assert Noted.dead == n + 1 and r() is None
for _ in range(100):
    kept(Noted, m.keep)
    kept(lambda: Sub(1.0, 2.0), m.keep)
    kept(lambda: Sub(1.0, 2.0), lambda v: v.keep())
    kept(lambda: Sub(1.0, 2.0), lambda v: (v.keep(), v.norm(), v + v))
    assert m.take() is None
";

const ITERATION_IN_C: &str = "
def collect(it):
    return [x for x in it]
def value(it):
    return (yield from it)
for n in range(120):
    want = list(range(1000, 1000 + n % 9))
    assert collect(m.count(n % 9)) == list(m.count(n % 9)) == want
    assert collect(m.count(n % 9, 1)) == want
    assert m.length(m.count(n % 9)) == m.length(iter(want)) == m.length(range(n % 9)) == n % 9
    assert m.length(x for x in want) == m.length(tuple(want)) == n % 9
    assert raised(collect, m.count(3, 2)) == raised(m.length, m.count(3, 2)) == 'ValueError'
    g = value(m.count(2, 1))
    assert (next(g), next(g)) == (1000, 1001)
    try:
        next(g)
    except StopIteration as e:
        assert e.value == 2
    it = m.count(1)
    assert (next(it), next(it, None), next(it, 5)) == (1000, None, 5)
    def broken():
        yield 1
        raise KeyError
    assert raised(m.length, broken()) == 'KeyError'

def through(it):
    got = yield from it
    return got
class Waits:
    def __init__(self, it):
        self.it = it
    def __await__(self):
        return self.it
async def wait(it):
    return await Waits(it)
def result(g):
    try:
        g.send(None)
    except StopIteration as e:
        return e.value
for n in range(200):
    want = [1000 + i for i in range(n % 5)]
    assert list(through(m.count(n % 5))) == want
    for g in through(m.count(n % 5, 1)), wait(m.count(n % 5, 1)):
        for w in want:
            assert g.send(None) == w
        assert result(g) == n % 5
    g = through(m.count(3))
    next(g)
    assert raised(g.send, 5) == 'AttributeError'
    assert raised(list, through(m.count(3, 2))) == 'ValueError'
";

#[test]
fn calls_between_python_and_an_extension() {
    let Some(ext) = option_env!("WEAVEPY_CAPI_CALLS_EXTENSION").map(PathBuf::from) else {
        eprintln!("WEAVEPY_CAPI_CALLS_EXTENSION not set: skipping");
        return;
    };
    if !ext.is_file() {
        eprintln!("extension path missing: {}: skipping", ext.display());
        return;
    }
    let tmp = tempfile::tempdir().expect("mktemp");
    std::fs::copy(&ext, tmp.path().join("_calls.so")).expect("staging extension");
    let dir = tmp.path().display().to_string();
    // Each driver is a module of its own: `exec(compile(source, name, ...))`.
    let mut driver = format!("import sys\nsys.path.insert(0, {dir:?})\n");
    for (name, body) in [
        ("every_calling_convention", EVERY_CALLING_CONVENTION),
        ("a_type_with_c_slots", A_TYPE_WITH_C_SLOTS),
        ("a_receiver_of_another_type", A_RECEIVER_OF_ANOTHER_TYPE),
        (
            "a_python_subclass_overrides_slots",
            A_PYTHON_SUBCLASS_OVERRIDES_SLOTS,
        ),
        (
            "containers_that_change_between_calls",
            CONTAINERS_THAT_CHANGE_BETWEEN_CALLS,
        ),
        (
            "values_are_released_with_their_last_reference",
            VALUES_ARE_RELEASED_WITH_THEIR_LAST_REFERENCE,
        ),
        ("iteration_in_c", ITERATION_IN_C),
    ] {
        let source = format!("{PRELUDE}{body}");
        driver.push_str(&format!(
            "exec(compile({source:?}, {name:?}, 'exec'), {{'__name__': {name:?}}})\n"
        ));
    }
    // (An unoptimized interpreter needs more than a test thread's 2 MiB.)
    std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(move || {
            let opts = RunOptions::new("<calls-test>").with_flags(InterpreterFlags::default());
            if let Err(err) = run_source_with_options(&driver, &opts) {
                panic!("driver failed:\n{}", err.format("", "<calls-test>"));
            }
        })
        .expect("spawn test thread")
        .join()
        .expect("test thread panicked");
}
