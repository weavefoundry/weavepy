//! Integration test: values that an extension builds, keeps, changes, and
//! hands back.
//!
//! `build.rs` compiles `tests/capi_ext/_values.c` against the vendored stock
//! CPython 3.14 headers. The drivers run each operation in a loop, so that
//! compiled code takes it too, and check that a value is the same whichever
//! side holds it: scalars with an allocator of the extension's own, the
//! tuples and lists that C fills, text that grows in place, and references
//! that C keeps past the call. Every one of them passes on CPython 3.14 with
//! the same extension.
//!
//! One interpreter runs them all: a static type like the extension's stays
//! bound to the first interpreter that loads it.
//!
//! Skipped (passes) when the build host has no C compiler.

use std::path::PathBuf;

use weavepy::{run_source_with_options, InterpreterFlags, RunOptions};

const PRELUDE: &str = "
import contextvars
import _values as m
Num, Row = m.Num, m.Row

def raised(f, *args):
    try:
        f(*args)
    except Exception as e:
        return type(e).__name__, str(e)
    return None

class Noted:
    dead = 0
    def __del__(self):
        Noted.dead += 1

def add(a, b): return a + b
";

const A_NUMBER_OF_THE_EXTENSIONS_OWN: &str = "
class Other:
    def __radd__(self, x): return 'radd', x
    def __add__(self, x): return 'add', x
    def __lt__(self, x): return 'lt'
    def __gt__(self, x): return 'gt'

def div(a, b): return a / b
def lt(a, b): return a < b
def eq(a, b): return a == b
def ne(a, b): return a != b
def test(a, b):
    if a < b: return 1
    return 0
def fold(xs):
    t = 0
    for x in xs: t += x
    return t
def half(a): return a.half
def missing(a): return a.missing
def item(a): return a.item()
def plus(a, b): return a.plus(1, b, 2.5)
def conv(a): return float(a), int(a), bool(a), hash(a), str(a)
f, g, o = Num(3.0), Num(5.0), Other()
for i in range(300):
    assert repr(add(f, g)) == 'Num(8)' and repr(add(f, 2)) == repr(add(2, f)) == 'Num(5)'
    assert repr(add(f, 0.5)) == 'Num(3)' and repr(add(f, True)) == 'Num(4)'
    assert add(f, o) == ('radd', f) and add(o, f) == ('add', f)
    assert repr(f - g) == 'Num(-2)' and repr(f * 4) == 'Num(12)'
    assert type(lt(f, g)) is Num and bool(lt(f, g)) and not lt(g, f)
    assert (test(f, g), test(g, f), test(f, 9), test(1, f)) == (1, 0, 1, 1)
    assert eq(f, 3) is eq(3.0, f) is True and eq(f, g) is eq(f, 'x') is eq(f, None) is False
    assert ne(f, 3) is False and ne(f, 'x') is ne(None, f) is True
    assert lt(f, o) == 'gt' and lt(o, f) == 'lt'
    assert repr(fold([f, g, f])) == 'Num(11)'
    assert half(g).item() == 2.5 and item(f) == 3.0 and repr(plus(f, g)) == 'Num(11)'
    assert conv(f) == (3.0, 3, True, 4, 'Num(3)')
    x = f
    x += 1
    assert repr(x) == 'Num(4)' and repr(f) == 'Num(3)'
for i in range(200):
    assert raised(add, f, 'x') == ('TypeError', \"unsupported operand type(s) for +: '_values.Num' and 'str'\")
    assert raised(add, None, f)[0] == raised(lt, f, 'x')[0] == raised(lt, None, f)[0] == 'TypeError'
    assert raised(div, f, 0) == ('ZeroDivisionError', 'Num by zero')
    was = m.compared()
    assert raised(lt, f, 13) == raised(test, f, 13) == raised(eq, f, 13.0) == ('ValueError', 'unlucky')
    assert m.compared() == was + 3
    assert raised(half, Num(-1.0)) == ('AttributeError', 'no half')
    assert raised(missing, f) == ('AttributeError', \"'_values.Num' object has no attribute 'missing'\")
    assert raised(setattr, f, 'half', 1)[0] == raised(setattr, f, 'other', 1)[0] == 'AttributeError'
    assert raised(plus, f, 'x') == ('TypeError', 'plus() of numbers')
    assert getattr(f, 'missing', 7) == 7 and hasattr(f, 'half') and not hasattr(Num(-1.0), 'half')
def same(a, b):
    n = 0
    for i in range(3):
        if a is b: n += 1
        if a is not b: n -= 10
    return n
twins = [same(m.same(g)[0], g) for i in range(400)] + [same(f, g) for i in range(400)]
assert twins == [3] * 400 + [-30] * 400
b = f.item
assert b() == 3.0 and Num.item(g) == 5.0 and Num.half.__get__(g).item() == 2.5
assert sorted([g, f, Num(1.0)], key=float)[0].item() == 1.0
assert {f: 1}[Num(3.0)] == 1 and max(f, g) is g and sum([f, g]).item() == 8.0
";

const AN_ARRAY_OF_THEM: &str = "
def under(r, x):
    q = r < x
    return q
def both(r, x): return [bool(v) for v in r < x]
def items(r): return [v.item() for v in r]
def walk(r):
    n = 0
    for v in r: n += float(v)
    return n
r = Row(6)
for i in range(300):
    q = under(r, 3)
    assert type(q) is Row and len(q) == 6 and items(q) == [1.0, 1.0, 1.0, 0.0, 0.0, 0.0]
    assert both(r, 1) == [True] + [False] * 5 and items(r > 4) == [0.0] * 5 + [1.0]
    assert items(r) == [0.0, 1.0, 2.0, 3.0, 4.0, 5.0] and walk(r) == 15.0
    assert r.shape == (6, None) and items(Row(0)) == [] and walk(Row(13)) == 78.0
    assert raised(walk, Row(14)) == raised(items, Row(20)) == ('ValueError', 'unlucky')
    assert raised(under, r, 'x')[0] == 'TypeError'
    assert raised(lambda: r[6]) == ('IndexError', 'index 6 of 6')
    it = iter(r)
    assert next(it).item() == 0.0 and [v.item() for v in it] == [1.0, 2.0, 3.0, 4.0, 5.0]
    assert next(it, None) is None and next(it, 4) == 4
    assert [v.item() for v in map(add, r, r)][1:3] == [2.0, 4.0]
    a, b, *c = r
    assert (a.item(), b.item(), len(c)) == (0.0, 1.0, 4)
def upto(r, n):
    it = iter(r)
    for v in it:
        if v.item() == n: break
    return it, [v.item() for v in it]
for i in range(300):
    it, rest = upto(r, 2.0)
    assert rest == [3.0, 4.0, 5.0] and next(it, None) is None and list(it) == []
    assert upto(r, 9.0)[1] == [] and len(list(zip(r, r))) == 6 and len(set(map(id, [r, r]))) == 1
    assert raised(setattr, Row, '__getitem__', None) == (
        'TypeError', \"cannot set '__getitem__' attribute of immutable type '_values.Row'\")
    assert raised(delattr, Num, 'item') == (
        'TypeError', \"cannot set 'item' attribute of immutable type '_values.Num'\")
";

const CALLS_THROUGH_A_NAME: &str = "
plus, same, message = Num(2.0).plus, m.same, m.message
def saved(x): return plus(x)
def loop(n):
    t = 0
    for i in range(n): t += plus(i).item()
    return t
def pair(a, b): return same((a, b), a, b)
def swapped(f): return f(1)
for i in range(400):
    assert saved(i).item() == i + 2.0 and raised(saved, 'x')[0] == 'TypeError'
    assert swapped(plus).item() == 3.0 and swapped(Num(5.0).plus).item() == 6.0
    assert swapped(abs) == 1 and swapped([1, 1].count) == 2
    a, b = Noted(), Num(float(i))
    assert pair(a, b) == ((a, b), a, b) and pair(a, a) == ((a, a), a, a)
    del a
    assert Noted.dead == i + 1
assert loop(500) == sum(range(500)) + 1000.0
for n, k in ((0, 0), (7, 12), (-1, 5), (-2 ** 31, 2 ** 40), (2 ** 31 - 1, 2 ** 63 - 1)):
    shown = f'caf\u{e9}|{n}|{n}|{n % 2 ** 32}|{k}|{k}|{k}|{k}|{k}|{n:5d}|ca|%|ff|z.'
    assert raised(message, KeyError, n, k, 'caf\u{e9}') == ('KeyError', repr(shown))
    assert raised(message, OSError, n, k, 'caf\u{e9}') == ('OSError', shown)
assert raised(message, OSError, 1, 1, '')[1][:5] == '|1|1|'
assert raised(message, int, 1, 1, 'a')[0] == 'SystemError'
assert len(raised(message, ValueError, 1, 1, 'x' * 3000)[1]) > 3000
";

const TUPLES: &str = "
def pack(*args):
    return m.same(*args)
n = 0
for i in range(400):
    a, b = Noted(), Noted()
    t = m.nested(a, b)
    assert t[0][0] is t[1][0] is t[2] is a and t[0][1] is b and [len(x) for x in t[:2]] == [2, 1]
    assert pack(a, i) == (a, i) and pack() == () and len(pack(*range(12))) == 12
    m.keep(a, b, 1)
    del t, a, b
    assert Noted.dead == n
    t = m.take()
    assert type(t) is tuple and t[2] == 1 and hash(t[2:]) == hash((1,))
    del t
    n += 2
    assert Noted.dead == n and m.take() is None
";

const LISTS: &str = "
def shown(l):
    seen.append(list(l))
    whole.append(l)
for i in range(300):
    n = i % 23
    want = list(range(n))
    assert m.list(n, 0) == m.list(n, 1) == m.list(n, 2) == want
    l = m.list(n, i % 3)
    l.append('x')
    l.insert(0, 'y')
    assert l == ['y', *want, 'x'] and len(l) == n + 2
    seen, whole = [], []
    l = m.shown(shown)
    assert seen == [[1000], [1000, 1001], [1000, 1001, 1002], [1000, 1001, 1002, 1003]]
    assert all(w is l for w in whole) and l == ['first', 1001, 1002, 1003]
    l = m.itself()
    assert l[0] is l and repr(l) == '[[...]]'
    l.clear()
    l = m.start()
    o = Noted()
    was = Noted.dead
    assert m.grow(1) == 1 and l == [1]
    l.append(2)
    assert m.grow(o) == 3 and l == [1, 2, o]
    del l[0]
    assert m.grow(4) == 3 and l[2] == 4
    del o, l
    m.start()
    assert Noted.dead == was + 1
";

const A_LIST_THAT_BOTH_SIDES_WRITE: &str = "
def step(l, i, o):
    l[0] = i
    a = m.peek()
    m.poke(1, o)
    b = l[1]
    l[1] = b
    c = m.peek()
    l[2], l[0] = l[0], l[2]
    return a, b, c, m.peek()
l = m.start()
l += [None, 'x', 2.5]
idle = m.peek()
for i in range(401):
    assert m.peek() == idle
    o = Noted() if i % 3 else i
    a, b, c, d = step(l, i, o)
    assert a[0] == i and a[1:] == idle[1:] and b is o
    assert c[0] == i and c[1] is o and c[2] == idle[2]
    assert d[0] == idle[2] and d[1] is o and d[2] == i
    assert l == list(d)
    if i % 50 == 0:
        l.append(i)
        assert m.peek()[-1] == i and m.grow('g') == len(l) and l[-1] == 'g'
        del l[3:]
        assert len(m.peek()) == 3
        m.poke(0, i)
        l.reverse()
        assert m.peek()[2] == l[2] == i and m.peek() == tuple(l)
    idle = m.peek()
    del a, b, c, d
was = Noted.dead
del l, o, idle
m.start()
assert Noted.dead == was + 1 and m.peek() == ()
";

const OBJECTS_THAT_OWN_OTHERS: &str = "
Link = m.Link
def chain(end, n, first):
    for i in range(n):
        end = Link(end, first, i)
    return end
for i in range(300):
    was, n = Noted.dead, i % 9 + 1
    a, b = chain(Noted(), n, 1), chain(Noted(), n, 0)
    assert a.tags() == b.tags() == list(range(n))[::-1]
    del a
    c = chain(Noted(), n, i % 2)
    assert Noted.dead == was + 1 and b.tags() == c.tags()
    both = [Link(b, 1, 50), Link(c, 0, 60), Link(b, 0, 70)]
    del b, c
    assert Noted.dead == was + 1 and [x.tags()[0] for x in both] == [50, 60, 70]
    x = Num(float(i))
    both.clear()
    assert Noted.dead == was + 3 and x.item() == i and (x + x).item() == 2 * i
";

const NUMBERS_TEXT_SETS_AND_DICTS: &str = "
many = list(range(-300, 40000)) + [x * 0.5 for x in range(40000)] + [1 << 70, -(1 << 64)]
assert m.same(*many) == tuple(many)
assert [m.same(x)[0] for x in many] == many
assert [type(m.same(x)[0]) for x in (True, 1, 1.0, 300)] == [bool, int, float, int]
kept = [m.same(x + 100000, x * 0.25) for x in range(3000)]
assert kept == [(x + 100000, x * 0.25) for x in range(3000)]
for i in range(200):
    s, e, b = 'ab' + str(i), '\\u20ac' + str(i), b'ab%d' % i
    held = (s, e, b, hash(s), len(e))
    assert m.text(s, 'cd', 3) == s + 'cdcdcd' and m.text(e, 'x', 40) == e + 'x' * 40
    assert m.text(s, '\\u20ac', 2) == s + '\\u20ac\\u20ac' and m.text(s, '\\U0001f600', 1)[-1] == '\\U0001f600'
    assert m.text(b, b'cd', 30) == b + b'cd' * 30 and m.text(b'', b'', 2) == b''
    assert (s, e, b, hash('ab' + str(i)), len(e)) == held and len(m.text(e, '\\xe9', 5)) == len(e) + 5
    z = m.frozen(range(i))
    assert type(z) is frozenset and z == frozenset(range(i)) and hash(z) == hash(frozenset(range(i)))
    assert m.frozen('hello') == frozenset('helo') and {z: 1}[frozenset(range(i))] == 1
    d = {k: k for k in range(i)}
    assert m.odd(d) == (i // 2, sum(range(1, i, 2))) and list(d) == list(range(1, i, 2))
    d[0] = 0
    assert list(d) == list(range(1, i, 2)) + [0]
assert m.text('', 'xy', 20000) == 'xy' * 20000
assert m.text(b'', b'xy', 20000) == b'xy' * 20000
";

const CALLS_FROM_C: &str = "
class Meth:
    __slots__ = ('v',)
    def __init__(self, v): self.v = v
    def get(self, d=0): return self.v, d
    def __call__(self, *a): return self.v, len(a)
c, k = contextvars.ContextVar('c'), contextvars.ContextVar('k', default=5)
def ctx(v, x):
    v.set(x)
    return m.context(v), m.context(v, 'd')
def star(*args): return len(args), args[-1:]
for i in range(300):
    o = Noted()
    assert m.many(star, o) == ((1, (o,)), (19, (o,)), (0, ()))
    assert m.many(Meth(i), o) == ((i, 1), (i, 19), (i, 0))
    assert m.method(Meth(i), 'get') == (i, 0) and m.method(Meth(i), 'get', 3) == (i, 3)
    assert m.method([3, 1], 'index', 1) == 1 and m.method('a,b', 'split', ',') == ['a', 'b']
    assert m.method(Num(2.0), 'item') == 2.0 and m.method(Num(2.0), 'plus', 1).item() == 3.0
    assert raised(m.method, 'a', 'nope')[0] == 'AttributeError'
    assert raised(m.method, [], 'index', 1)[0] == 'ValueError'
    assert (m.context(c), m.context(c, 'd'), m.context(k), m.context(k, 'd')) == ('nothing', 'd', 5, 'd')
    assert contextvars.copy_context().run(ctx, c, o) == (o, o)
    assert contextvars.copy_context().run(ctx, k, i) == (i, i)
    assert m.context(c) == 'nothing' and m.context(k) == 5
    t = c.set(1)
    assert m.context(c, 2) == 1
    c.reset(t)
    assert m.context(c, 2) == 2
assert raised(m.context, 5) is not None
vs = [contextvars.ContextVar(str(i), default=Num(float(i))) for i in range(6)]
vs += [contextvars.ContextVar('n%d' % i) for i in range(6)]
def look(): return [m.context(v) for v in vs]
usual = [v.get() for v in vs[:6]] + ['nothing'] * 6
for i in range(200):
    assert look() == usual and all(a is b for a, b in zip(look()[:6], usual))
    v, j = vs[i % 12], i % 12
    t = v.set(i)
    assert look()[j] == i and [m.context(w, 'd') for w in vs].count('d') == 11
    assert contextvars.Context().run(look) == usual
    v.reset(t)
    assert look() == usual and m.context(contextvars.ContextVar('new', default=i)) == i
    assert m.context(contextvars.ContextVar('new')) == 'nothing'
";

#[test]
fn values_that_an_extension_builds_and_keeps() {
    let Some(ext) = option_env!("WEAVEPY_CAPI_VALUES_EXTENSION").map(PathBuf::from) else {
        eprintln!("WEAVEPY_CAPI_VALUES_EXTENSION not set: skipping");
        return;
    };
    if !ext.is_file() {
        eprintln!("extension path missing: {}: skipping", ext.display());
        return;
    }
    let tmp = tempfile::tempdir().expect("mktemp");
    std::fs::copy(&ext, tmp.path().join("_values.so")).expect("staging extension");
    let dir = tmp.path().display().to_string();
    // Each driver is a module of its own: `exec(compile(source, name, ...))`.
    let mut driver = format!("import sys\nsys.path.insert(0, {dir:?})\n");
    for (name, body) in [
        (
            "a_number_of_the_extensions_own",
            A_NUMBER_OF_THE_EXTENSIONS_OWN,
        ),
        ("an_array_of_them", AN_ARRAY_OF_THEM),
        ("calls_through_a_name", CALLS_THROUGH_A_NAME),
        ("tuples", TUPLES),
        ("lists", LISTS),
        ("a_list_that_both_sides_write", A_LIST_THAT_BOTH_SIDES_WRITE),
        ("objects_that_own_others", OBJECTS_THAT_OWN_OTHERS),
        ("numbers_text_sets_and_dicts", NUMBERS_TEXT_SETS_AND_DICTS),
        ("calls_from_c", CALLS_FROM_C),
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
            let opts = RunOptions::new("<values-test>").with_flags(InterpreterFlags::default());
            if let Err(err) = run_source_with_options(&driver, &opts) {
                panic!("driver failed:\n{}", err.format("", "<values-test>"));
            }
        })
        .expect("spawn test thread")
        .join()
        .expect("test thread panicked");
}
