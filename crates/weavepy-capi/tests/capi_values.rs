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

const ATTRIBUTES_AND_CLASSES: &str = "
Kind, Hook = m.Kind, m.Hook
def has(o): return hasattr(o, 'nope'), hasattr(o, 'half'), hasattr(o, 'kind'), hasattr(o, 'first')
def get(o): return getattr(o, 'nope', None), getattr(o, 'item', None) is None, getattr(o, 'half', 5)
def of(o, v): return o.kind.type(v)
def size(o): return o.kind.size
def kind(o): return o.kind
def made(k, v): return k.type(v)
def new(T, *a): return T(*a)
def one(v): return Num(v)
def sometimes(o): return hasattr(o, 'sometimes'), getattr(o, 'sometimes', None)
row, none, num, low, bad = Row(3), Row(0), Num(4.0), Num(-4.0), Num(13.0)
class Mine:
    nope, half = 1, 2
mine = Mine()
hook, empty = Hook(), Kind()
for i in range(400):
    assert has(row) == (False, False, True, True) and has(none) == (False, False, True, False)
    assert has(num) == (False, True, True, False) and has(low) == (False, False, True, False)
    assert has(mine) == (True, True, False, False)
    assert raised(has, bad) == raised(kind, bad) == ('ValueError', 'unlucky')
    a, b, half = get(num)
    assert (a, b, half.item()) == (None, False, 2.0) and get(low) == (None, False, 5)
    assert get(row) == (None, True, 5) and get(mine) == (1, True, 2)
    x = of(row, i)
    assert type(x) is Num and x.item() == i and of(num, 2.5).item() == 2.5
    assert raised(of, num, 'x')[0] == 'TypeError' and raised(of, bad, 1) == ('ValueError', 'unlucky')
    assert size(row) == size(num) == 8 and kind(row) is kind(num) and kind(row).type is Num
    assert raised(made, empty, 1)[0] == 'AttributeError' and hasattr(empty, 'type') is False
    assert made(Kind(Row), 3).shape == (3, None) and made(Kind(str), 3) == '3'
    assert one(i).item() == i and raised(one, 'x')[0] == 'TypeError'
    assert new(Num).item() == 0.0 and raised(new, Num, 1, 2)[0] == 'TypeError'
    assert raised(new, Row)[0] == raised(new, Row, 1.5)[0] == 'TypeError' and len(new(Row, 4)) == 4
    x, y = sometimes(hook)
    assert x is True and y is None
    assert raised(lambda: hook.nope)[0] == raised(lambda: num.nope)[0] == 'AttributeError'
";

const KEYWORDS: &str = "
def named(a, b, c): return m.named(a, b, None, key=c, where=True, out=None)
def quick(a, b, c): return m.quick(a, b, None, key=c, where=True, out=None)
def only(c): return m.named(key=c), m.quick(key=c)
def none(a): return m.named(a), m.quick(a)
def spread(a, k): return m.named(*a, **k), m.quick(*a, **k)
def wrong(): return m.same(1, key=2)
row, num = Row(2), Num(1.0)
for i in range(400):
    for v in (i, i * 0.5, 'k%d' % i, None, False, row, num, Num, [i], (i, None), {i: i}, Noted):
        want = ((row, v, None), {'key': num, 'where': True, 'out': None})
        a, b = named(row, v, num), quick(row, v, num)
        assert a == b == want and list(a[1]) == list(b[1]) == ['key', 'where', 'out']
        assert all(p is q for p, q in zip(a[0], want[0])) and a[1]['key'] is num
        assert only(v) == (((), {'key': v}), ((), {'key': v}))
        assert none(v) == (((v,), None), ((v,), {}))
        assert spread([v, 1], {'a': v, 'b': True}) == (((v, 1), {'a': v, 'b': True}),) * 2
    was, o = Noted.dead, Noted()
    a = quick(o, o, o), named(o, o, o)
    del o
    assert Noted.dead == was
    del a
    assert Noted.dead == was + 1
    many = {'k%d' % j: j for j in range(12)}
    assert spread(range(9), many) == ((tuple(range(9)), many),) * 2
    assert raised(wrong) is not None and raised(wrong)[0] == 'TypeError'
";

const LOOPS_OVER_AN_ARRAY: &str = "
def total(r):
    t = 0.0
    for x in r: t += x.item()
    return t
def pairs(r, s):
    out = []
    for x in r:
        for y in s:
            if y.item() > 1.0: break
            out.append((x.item(), y.item()))
    return out
def caught(r):
    n = 0
    try:
        for x in r: n += 1
    except ValueError as e: return n, str(e), e.__context__
    else: return n, None, None
def yielded(r):
    for x in r: yield x.half
def inside(r):
    try: raise KeyError('k')
    except KeyError as e:
        for x in r: pass
        return e.args, e.__context__
def last(r):
    for x in r: pass
    return x
rows = [Row(n) for n in range(6)]
for i in range(300):
    n = i % 6
    assert total(rows[n]) == sum(range(n)) and total([num for num in rows[n]]) == total(rows[n])
    assert pairs(rows[2], rows[4]) == [(0.0, 0.0), (0.0, 1.0), (1.0, 0.0), (1.0, 1.0)]
    assert caught(rows[n]) == (n, None, None) and caught(Row(15)) == (13, 'unlucky', None)
    assert [x.item() for x in yielded(rows[n])] == [k / 2 for k in range(n)]
    assert inside(rows[n]) == (('k',), None) and last(rows[5]).item() == 4.0
    assert raised(last, rows[0])[0] == 'UnboundLocalError'
    assert raised(total, Num(1.0)) == ('TypeError', \"'_values.Num' object is not iterable\")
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

const CALLABLES_OF_THE_EXTENSIONS_OWN: &str = "
import gc, sys, weakref
Caller = m.Caller
def rel(a, b=None): return (a, b)
def same(a, b=None): return a, b
def loop(a, b=0):
    t = 0
    for i in range(30): t += i * a + b
    return t
def make(a, b=None):
    if b is None: b = [a]
    c = {'a': a, 'b': b}
    return len(c) + len(b)
def deep(a, b=None): return make(a, b)
def boom(a, b=None): raise ValueError(a)
def names(*args, **kwargs): return args, sorted(kwargs.items())
def only(a, *, k, j=2): return a, k, j
def gen(a, b=1):
    yield a
    yield b
class Hooked:
    hook = 'here'
class Raises:
    @property
    def hook(self): raise KeyError('hook')
class Quiet:
    @property
    def hook(self): raise AttributeError('hook')
class Asked:
    def __getattr__(self, name): return 'asked ' + name
class K:
    def m(self, a, b=3): return a, b
    @classmethod
    def c(cls, a, b=4): return cls, a, b
    @staticmethod
    def s(a, b=5): return a, b
    def __call__(self, a, b=6): return a, b
plain, disp = Caller(None, same), Caller(rel, same)
fast, body, down = Caller(rel, loop), Caller(rel, make), Caller(rel, deep)
def calls(n):
    for i in range(n):
        assert plain(i) == (i, None) and plain(i, 2) == (i, 2) and plain(i, b=2) == (i, 2)
        assert plain(b=i, a=1) == (1, i) and plain(*(1, 2)) == (1, 2) and plain(**{'a': i}) == (i, None)
        assert disp(i) == (i, None) and disp(1, b=i) == (1, i)
        assert fast(2, 1) == 900 and body(i) == 3 and body([1], [2]) == 3 and down(i, 'ab') == 4
        assert disp(Hooked()) == 'here' and disp(1, Hooked()) == 'here' and disp(Asked()) == 'asked hook'
        q = Quiet()
        assert disp(q) == (q, None)
calls(400)
for i in range(100):
    assert raised(disp, Raises()) == ('KeyError', repr('hook'))
    assert raised(Caller(None, boom), i) == ('ValueError', str(i))
    assert raised(Caller(boom, same), i) == ('ValueError', str(i))
    assert raised(Caller(len, same), 5)[0] == 'TypeError'
    assert raised(plain)[0] == 'TypeError' and raised(plain, 1, 2, 3)[0] == 'TypeError'
def keywords(n):
    k = K()
    for i in range(n):
        assert m.call(names, 1, z=i, a=2) == ((1,), [('a', 2), ('z', i)])
        assert m.call(only, i, k=1) == (i, 1, 2) and m.call(only, i, j=3, k=1) == (i, 1, 3)
        assert m.call(k.m, i) == (i, 3) and m.call(k.m, i, b=1) == (i, 1) and m.call(k.m, b=i, a=2) == (2, i)
        assert m.call(K.c, i, b=1) == (K, i, 1) and m.call(K.s, i, b=1) == (i, 1)
        assert m.call(k, i, b=1) == (i, 1) and m.call(K.m, k, i, b=1) == (i, 1)
        assert list(m.call(gen, i, b=2)) == [i, 2] and m.call(dict, a=i) == {'a': i}
        assert m.call(lambda x, y=1: x + y, i, y=2) == i + 2
        assert m.call(sorted, [2, 1, i + 3], reverse=True) == [i + 3, 2, 1]
        assert m.call(plain, i, b=2) == (i, 2) and m.call(m.call, same, i, b=2) == (i, 2)
keywords(300)
for i in range(60):
    assert 'k' in raised(lambda: m.call(only, 1))[1]
    assert raised(lambda: m.call(only, 1, k=1, q=2))[0] == 'TypeError'
    assert raised(lambda: m.call(same, 1, a=2))[0] == 'TypeError'
    assert raised(lambda: m.call(K().m, 1, self=2))[0] == 'TypeError'
    assert raised(lambda: m.call(boom, i, b=1)) == ('ValueError', str(i))
# What a callback drops goes when it would without C in between.
order = []
class Drop:
    def __init__(self, n): self.n = n
    def __del__(self): order.append(self.n)
def drops(a, b=None):
    x = Drop('x')
    order.append('in')
    x = None
    order.append('out')
    y = Drop('y')
    return a
def held(a, b=None):
    order.append('then')
    return a
for i in range(300):
    del order[:]
    assert m.call(drops, i) == i
    order.append('after')
    assert order == ['in', 'x', 'out', 'y', 'after'], order
    del order[:]
    r = m.call(held, Drop('arg'))
    assert order == ['then']
    r = None
    assert order == ['then', 'arg']
    del order[:]
    assert m.twice(held, Drop('t'))[1].n == 't'
    order.append('after')
    assert order == ['then', 'then', 't', 'after'], order
def refs(o):
    r = weakref.ref(o, lambda _: order.append('gone'))
    del o
    return r
def dies(a):
    o = Drop('o')
    r = weakref.ref(o, lambda _: order.append('gone'))
    del o
    assert r() is None
    return len(order)
for i in range(300):
    del order[:]
    assert m.call(dies, 1) == 2 and order == ['o', 'gone'], order
class Cycle:
    dead = 0
    def __init__(self): self.me = self
    def __del__(self): Cycle.dead += 1
def cycles(n):
    for i in range(n): Cycle()
    gc.collect()
    return Cycle.dead
for i in range(5): assert m.call(cycles, 50) == 50 * (i + 1)
def recurse(n): return 0 if n == 0 else 1 + m.call(recurse, n - 1)
for i in range(50): assert m.call(recurse, 20) == 20
def endless(a): return m.call(endless, a)
assert raised(m.call, endless, 1)[0] == 'RecursionError'
def frames(a): return sys._getframe().f_code.co_name, sys._getframe(1).f_code.co_name
def outer(): return m.call(frames, 1)
for i in range(200): assert outer() == ('frames', 'outer')
seen = []
def tracer(frame, event, arg):
    if frame.f_code.co_name in ('rel', 'same'): seen.append((event, frame.f_code.co_name))
    return None
sys.setprofile(tracer)
try: disp(1)
finally: sys.setprofile(None)
assert seen == [('call', 'rel'), ('return', 'rel'), ('call', 'same'), ('return', 'same')], seen
";

const PROBES_AND_CONVERSIONS: &str = "
import types
class Plain: pass
class Slots: __slots__ = ('x', 'y')
class Has:
    def __init__(self): self.name = 1
class Hook:
    def __getattr__(self, name):
        if name == 'yes': return 'hooked'
        if name == 'bad': raise KeyError(name)
        raise AttributeError(name)
class Every:
    def __getattribute__(self, name):
        if name == 'yes': return 'every'
        raise AttributeError(name)
class Tells:
    def __getattribute__(self, name): return 'told ' + name
class Shadow:
    def __init__(self): self.__dict__['x'] = 'own'
    @property
    def x(self): return 'property'
class Prop:
    @property
    def none(self): raise AttributeError('none')
    @property
    def bad(self): raise ValueError('bad')
    @property
    def good(self): return 7
class Meta(type):
    def __getattr__(cls, name):
        if name == 'meta': return 'meta'
        raise AttributeError(name)
class Under(metaclass=Meta): pass
slots = Slots()
slots.x = 1
mod = types.ModuleType('mod')
mod.there = 3
def yes(v): return [1, 1, (1, v), (1, v)]
no = [0, 0, 0, 0]
def bad(t): return [t] * 4
def probes(n):
    has, own = Has(), Plain()
    for i in range(n):
        own.late = i
        assert m.probe(own, 'late') == yes(i)
        del own.late
        assert m.probe(own, 'late') == no
        for o in (1, 'a', 2.5, None, [], {}, (), own, Plain, slots, has, mod, len, Num(1.0), Num, Hook(), Every(), Under):
            assert m.probe(o, 'nothing') == no, o
        assert m.probe(has, 'name') == yes(1) and m.probe(slots, 'x') == yes(1) and m.probe(slots, 'y') == no
        assert m.probe(Hook(), 'yes') == yes('hooked') and m.probe(Hook(), 'bad') == bad(KeyError)
        assert m.probe(Every(), 'yes') == yes('every') and m.probe(Every(), '__class__') == no
        assert m.probe(Prop(), 'none') == no and m.probe(Prop(), 'bad') == bad(ValueError)
        assert m.probe(Prop(), 'good') == yes(7) and m.probe(Under, 'meta') == yes('meta')
        assert m.probe(mod, 'there') == yes(3) and m.probe(Num(3.0), 'kind') == yes(Num(3.0).kind)
        assert m.probe({'there': 1}, 'there') == no and m.probe(Tells(), '__class__') == yes('told __class__')
        assert m.probe(Shadow(), 'x') == yes('property')
        assert m.probe(int, 'real') == yes(int.real) and m.probe(5, 'real') == yes(5)
probes(200)
# A class that gains the attribute, and loses it.
class Late: pass
late = Late()
for i in range(400):
    assert m.probe(late, 'new') == no
    if i % 50 == 49:
        Late.new = i
        assert m.probe(late, 'new') == yes(i)
        del Late.new
class Map(dict):
    def __missing__(self, k):
        if k == 'bad': raise ValueError(k)
        raise KeyError(k)
for i in range(100):
    d = {'a': i}
    assert m.haskey(d, 'a') == [1, 1] and m.haskey(d, 'b') == [0, 0]
    assert m.haskey(Map(d), 'b') == [0, 0] and m.haskey(Map(d), 'bad') == [ValueError] * 2
    assert m.haskey([1], 'a') == [TypeError] * 2
class Truth:
    def __init__(self, v): self.v = v
    def __bool__(self):
        if self.v == 'raise': raise ValueError('truth')
        return self.v
class Sized:
    def __init__(self, n): self.n = n
    def __len__(self): return self.n
def test(x):
    if x: return 1
    return 0
def nots(x): return not x
def both(x, y): return bool(x), bool(y)
def conv(x): return float(x), int(x), str(x), repr(x)
def signs(x): return (-x).item(), abs(x).item(), -abs(x).item()
one, zero = Num(1.5), Num(0.0)
for i in range(400):
    assert test(one) == 1 and test(zero) == 0 and nots(zero) and not nots(one)
    assert both(one, zero) == (True, False) and type(bool(one)) is bool
    assert m.truth(one) == 1 and m.truth(zero) == 0
    assert conv(one) == (1.5, 1, str(one), repr(one)) and type(conv(one)[0]) is float
    assert signs(Num(-2.0)) == (2.0, 2.0, -2.0) and signs(one) == (-1.5, 1.5, -1.5)
    assert [bool(Num(float(k))) for k in range(3)] == [False, True, True]
    for v in (True, False): assert m.truth(Truth(v)) == v == test(Truth(v))
    assert m.truth(Sized(0)) == 0 and m.truth(Sized(3)) == 1 and m.truth([]) == 0 and m.truth('a') == 1
    assert raised(m.truth, Truth('raise')) == ('ValueError', 'truth') == raised(test, Truth('raise'))
    assert raised(m.truth, Truth(3))[0] == 'TypeError' and raised(m.truth, Sized(-1))[0] == 'ValueError'
def mixed(xs): return [bool(x) for x in xs], [-x for x in xs]
for i in range(200):
    a, b = mixed([one, 1, 0, 2.5, zero, True])
    assert a == [True, True, False, True, False, True] and b[1:4] == [-1, 0, -2.5] and b[0].item() == -1.5
";

/// An object of a Python class that C was given stays what it was: its
/// attributes, its slots, its class and its end are as before.
const OBJECTS_THAT_C_HAS_SEEN: &str = "
import copy, gc, weakref
log = []
class Plain:
    shared = 'class'
    def __init__(self, a=1):
        self.a = a
    def method(self): return self.a
    @property
    def twice(self): return self.a * 2
    @twice.setter
    def twice(self, v): self.a = v / 2
class Slots:
    __slots__ = ('x', 'y')
    def __init__(self): self.x = 1
class Drop:
    def __init__(self, n): self.n = n
    def __del__(self): log.append(self.n)
class Hooked:
    def __getattr__(self, name):
        if name.startswith('_'): raise AttributeError(name)
        return name.upper()
    def __setattr__(self, name, value): self.__dict__[name] = [value]
class Lists(list): pass
class Dicts(dict): pass
class Ints(int): pass
class Fault(ValueError):
    def __init__(self, *a):
        super().__init__(*a)
        self.extra = 1
class Truthy:
    def __init__(self): self.n = 0
    def __bool__(self): return self.n > 0
    def __eq__(self, o): return isinstance(o, Truthy) and o.n == self.n
    def __hash__(self): return self.n
def cross(o):
    m.same(o)
    return o
def everything(make, crossed):
    '''What a run of ordinary operations finds, of an object C has seen or not.'''
    see = cross if crossed else (lambda o: o)
    out = []
    o = see(make())
    for i in range(3):
        o.a = i
        out.append(o.a)
        o.b = [i]
        o.c = o.b
        out.append(sorted(vars(o)))
        del o.b
        out.append((hasattr(o, 'b'), getattr(o, 'b', None), o.__class__ is type(o), 'c' in o.__dict__))
        see(o)
    setattr(o, 'z', 5)
    out.append((o.z, getattr(o, 'z'), len(o.__dict__)))
    d = {'a': 7, 'k': 8}
    o.__dict__ = d
    o.new = 1
    out.append((d.get('new'), o.k, o.__dict__ is d))
    see(o)
    o.__dict__['late'] = 2
    out.append(o.late)
    twin = copy.copy(o)
    see(twin).late = 3
    out.append((o.late, twin.late, twin.__class__ is type(o)))
    return repr(out)
def pairs():
    for make in (Plain, Hooked, lambda: Lists([1]), lambda: Dicts(q=1), lambda: Ints(4), lambda: Fault('f', 2)):
        for i in range(60):
            assert everything(make, True) == everything(make, False), make
def stores(o, n):
    for i in range(n):
        o.a = i
        o.a += 1
        o.twice = o.a * 2
        if o.a != i + 1 or o.method() != i + 1 or o.twice != 2 * i + 2 or o.shared != 'class' or o.__class__ is not Plain:
            return i
    return n
def grows(make, crossed):
    '''Attributes added one after another, in the class's order and out of it.'''
    out = []
    for i in range(300):
        o = make()
        if crossed: m.same(o)
        o.p = i
        o.q = [i]
        if i % 3: o.r = o.q
        o.s = i
        out.append((o.a, o.p, o.q, o.s, getattr(o, 'r', None) is o.q, list(o.__dict__)))
    return out
class Grown(Plain): pass
def slots():
    for i in range(300):
        o = cross(Slots())
        o.y = [i]
        assert o.x == 1 and o.y == [i] and not hasattr(o, '__dict__')
        del o.x
        try: o.x
        except AttributeError: pass
        else: assert 0
        o.x = o
        assert o.x is o
        o.x = None
def truths():
    o, p = cross(Truthy()), Truthy()
    for i in range(300):
        o.n = i % 2
        p.n = 1
        assert bool(o) == (i % 2 == 1) and (o == p) == (i % 2 == 1) and hash(o) == i % 2 and (not o) == (i % 2 == 0)
def dies():
    for i in range(300):
        o = cross(Drop(i))
        w = weakref.ref(o)
        o.n = i
        assert w() is o
        o = None
        assert log == [i] and w() is None, (i, log)
        del log[:]
        o = Drop([i])
        m.keep(o)
        o.n = -i
        o = None
        assert log == []
        m.keep()
        assert log == [-i], (i, log)
        del log[:]
def cycles():
    refs = []
    for i in range(50):
        o = cross(Plain())
        o.me = o
        refs.append(weakref.ref(o))
    del o
    gc.collect()
    assert [r() for r in refs] == [None] * 50
def faults():
    for i in range(300):
        e = cross(Fault('a', i))
        e.extra = [i]
        e.args = (i,)
        assert e.args == (i,) and m.same(e)[0].args == (i,) and e.extra == [i]
        try: raise e from KeyError(i)
        except Fault as f: assert f is e and f.__cause__.args == (i,) and m.same(f)[0].__traceback__ is not None
class OfBase(m.Base):
    def __init__(self, v): self.v = v
class OfBare(m.Bare):
    def __init__(self, v): self.v = v
class OfSub(OfBase): pass
def of_c():
    for i in range(300):
        for make in (OfBase, OfBare, OfSub):
            o = make(2.0)
            if i % 3: m.same(o)
            o.v = i
            o.w = [i]
            assert o.v == i and o.w == [i] and o.__class__ is make and isinstance(o, make.__mro__[-2])
            if make is OfBare: assert o.three() == 3
            else:
                o.n = i
                cross(o).n += 1
                assert o.n == i + 1 and o.double() == 2 * i + 2 and sorted(vars(o)) == ['v', 'w']
            del o.w
            assert not hasattr(cross(o), 'w') and list(vars(o)) == ['v']
def reclassed():
    class A(Plain):
        who = 'a'
    class B(Plain):
        who = 'b'
    for i in range(300):
        o = cross(A())
        o.__class__ = B
        o.t = i
        assert o.who == 'b' and o.t == i and m.same(o)[0].__class__ is B and type(o) is B
pairs()
for i in range(3):
    o = cross(Plain())
    assert stores(o, 700) == 700 and stores(Plain(), 700) == 700
    assert m.same(o)[0].a == 700
assert grows(Grown, True) == grows(Grown, False)
for f in (slots, truths, dies, cycles, faults, of_c, reclassed): f()
";

const ERRORS_THAT_END_LOOPS: &str = "
class Seen(Exception): pass
def end(r, i):
    try: return r[i]
    except IndexError as e: return e
def drain(r):
    n = 0
    for x in r: n += 1
    return n
def looped(r):
    try:
        for x in r: pass
        raise Seen(1)
    except Seen as e: return e
def nested(r, s): return [(x.item(), y.item()) for x in r for y in s]
def depth(e):
    n, t = 0, e.__traceback__
    while t is not None: n, t = n + 1, t.tb_next
    return n
def handling(r):
    try: r[7]
    except IndexError as e:
        assert drain(r) == 3 and drain(Row(1)) == 1
        try: r[8]
        except IndexError as f: return e, f
rows, kept = [Row(n) for n in range(4)], []
for i in range(400):
    n = i % 4
    assert drain(rows[n]) == n
    e = end(rows[n], n)
    assert type(e) is IndexError and e.args == (f'index {n} of {n}',) and depth(e) == 1
    assert e.__context__ is e.__cause__ is None and vars(e) == {} and not e.__suppress_context__
    if i % 3 == 0: e.extra = i
    if i % 3 == 1: e.args = ('mine',)
    if i % 5 == 0: e.add_note('noted')
    if i % 7 == 0: e.__cause__ = Seen(i)
    kept.append(e)
    assert drain(rows[n]) == n and end(rows[n], n) is not e
    assert looped(rows[n]).__context__ is None
    a, b = handling(rows[3])
    assert b.__context__ is a and (a.args, b.args) == (('index 7 of 3',), ('index 8 of 3',))
    assert nested(rows[2], rows[3]) == [(x, y) for x in (0.0, 1.0) for y in (0.0, 1.0, 2.0)]
    it = iter(rows[n])
    assert len(list(it)) == n and next(it, 'end') == 'end' and list(it) == []
    assert raised(next, it) == ('StopIteration', '')
assert len({id(e) for e in kept}) == 400
for i, e in enumerate(kept):
    assert getattr(e, 'extra', None) == (i if i % 3 == 0 else None)
    assert e.args == (('mine',) if i % 3 == 1 else (f'index {i % 4} of {i % 4}',))
    assert getattr(e, '__notes__', None) == (['noted'] if i % 5 == 0 else None)
    assert (e.__cause__ is not None) == (i % 7 == 0)
def shared(r):
    it, out = iter(r), []
    for x in it:
        out.append(x.item())
        out.append(next(it, None) and 'more')
    return out
for i in range(300):
    assert shared(rows[3]) == [0.0, 'more', 2.0, None] and shared(rows[0]) == []
";

const ONE_AFTER_ANOTHER: &str = "
import gc, sys, weakref
def churn(n):
    out = []
    for i in range(n):
        a, b = Row(i % 5), Row(3)
        out.append((len(a), len(b), a.shape, [x.item() for x in b]))
        if i % 3 == 0: a = b
        if i % 7 == 0: m.keep(b)
        if i % 7 == 3: m.keep()
    return out
assert churn(400) == [(i % 5, 3, (i % 5, None), [0.0, 1.0, 2.0]) for i in range(400)]
held = [Row(i % 9) for i in range(300)]
assert len({id(r) for r in held}) == 300
del held[::2]
held += [Row(i % 9) for i in range(300)]
assert len({id(r) for r in held}) == 450 and [len(r) for r in held[150:]] == [i % 9 for i in range(300)]
class Sub(m.Base):
    dead = 0
class Noisy(m.Base):
    dead = 0
    def __del__(self): Noisy.dead += 1
class Slotted(m.Base):
    __slots__ = ('x',)
def subs(cls, n):
    for i in range(n):
        o = cls()
        assert o.n == 0 and not hasattr(o, 'x') and type(o) is cls
        o.n = i
        o.x = [o] if i % 5 == 0 and cls is not Slotted else i
        assert o.double() == 2 * i
        if cls is Sub:
            w = weakref.ref(o)
            assert w() is o
            if i % 4 == 0: o.__class__ = Noisy
            if i % 5:
                noisy = Noisy.dead
                del o
                assert w() is None and Noisy.dead == noisy + (i % 4 == 0)
for cls in (Sub, Noisy, Slotted, Sub): subs(cls, 300)
gc.collect()
assert Noisy.dead == 300 + 2 * 75
assert not any(type(o) in (Sub, Noisy, Slotted) for o in gc.get_objects())
def counts(r):
    a = sys.getrefcount(r)
    k = [r, r]
    b = sys.getrefcount(r)
    len(r), r.shape, r[0]
    return b - a, sys.getrefcount(r) - b
for i in range(300): assert counts(Row(2)) == (2, 0)
";

const SLOTS_FROM_COMPILED_CODE: &str = "
import operator, sys
def lengths(r): return len(r), r.__len__(), operator.length_hint(r)
def at(r, i): return r[i]
def shape(r): return r.shape
def first(r): return r.first
def nums(a, b): return a + b, a - b, a * b, a / b
def signs(a): return -a, abs(a), bool(a), float(a), int(a), hash(a)
def order(a, b): return a < b, a > b, a == b, a != b
def store(r, i, v): r[i] = v
def absent(a): return a.nope
class Right:
    def __radd__(self, o): return 'radd'
    def __rsub__(self, o): return NotImplemented
    def __eq__(self, o): return 'eq'
    def __index__(self): return 1
r, z, f, g = Row(4), Row(0), Num(6.0), Num(-4.0)
def all_of(n):
    for i in range(n):
        assert lengths(r) == (4, 4, 4) and lengths(z) == (0, 0, 0)
        assert at(r, 1).item() == at(r, True).item() == 1.0 and at(r, -1).item() == 3.0
        assert raised(at, r, 4) == ('IndexError', 'index 4 of 4')
        assert shape(r) == (4, None) and first(r).item() == 0.0
        assert raised(first, z) == ('AttributeError', 'empty') and raised(absent, r)[0] == 'AttributeError'
        assert [x.item() for x in nums(f, g)] == [2.0, 10.0, -24.0, -1.5]
        assert [x.item() for x in nums(f, 2)] == [8.0, 4.0, 12.0, 3.0]
        assert [x.item() for x in nums(9, f)] == [15.0, 3.0, 54.0, 1.5]
        assert raised(nums, f, 0) == ('ZeroDivisionError', 'Num by zero')
        assert raised(nums, f, 'x')[0] == raised(nums, None, f)[0] == 'TypeError'
        assert f + Right() == 'radd' and raised(operator.sub, f, Right())[0] == 'TypeError'
        x, y, *rest = signs(g)
        assert (x.item(), y.item(), rest) == (4.0, 4.0, [True, -4.0, -4, -3])
        assert [bool(x) for x in order(g, f)] == [True, False, False, True]
        assert raised(order, f, 13) == ('ValueError', 'unlucky') and raised(order, f, 'x')[0] == 'TypeError'
        assert raised(store, r, 0, 1)[0] == raised(len, f)[0] == raised(at, f, 0)[0] == 'TypeError'
seen = []
def trace(frame, event, arg):
    if event == 'c_call': seen.append(arg.__name__)
all_of(300)
sys.setprofile(trace)
try: all_of(3)
finally: sys.setprofile(None)
assert 'len' in seen or 'length_hint' in seen
all_of(100)
def kinds(o):
    return m.compared() is not None, m.truth(o), m.same(o, 1), m.nested(o, 2)[2], m.many(len_of, o)
def len_of(*a): return len(a)
def wrong():
    for f, args in ((m.compared, (1,)), (m.keep, (1, 2, 3)), (m.truth, ())):
        try: f(*args)
        except TypeError as e: assert e.args
        else: assert f is m.keep
def keyed(o):
    try: m.truth(x=o)
    except TypeError: return m.call(len_of, o)
for i in range(400):
    k = kinds(i)
    assert k[0] and k[1] == (i > 0) and k[2] == (i, 1) and k[3] == i and k[4] == (1, 19, 0) and keyed(i) == 1
    wrong()
m.keep()
";

const KEPT_BETWEEN_CALLS: &str = "
Caller = m.Caller
log = []
def seven(a, b, c, d, e, f, g): return a + g, (b, c), (d, e, f)
def nine(a, b=1, c=2, d=3, e=4, f=5, g=6, h=7, i=8): return [a, b, c, d, e, f, g, h, i]
def only(a, b=2, *, k=3, j): return a, b, k, j
def kept(a, out=[]):
    out.append(a)
    return len(out), out is kept.__defaults__[0]
def closes(a, b=0):
    def inner(): return a, b
    return inner
def fails(a, b=1):
    log.append(a)
    if b: raise KeyError(a, b)
    return b
def again(a, b=0): return b if a == 0 else m.call(again, a - 1, b + a)
def both(a, b=0): return b if a == 0 else both_c(a - 1, b=b + a)
both_c = Caller(None, both)
def shows(a, b=1): return sorted(locals().items())
def drops(a, b=None):
    a = None
    return b
fs = [Caller(None, f) for f in (seven, nine, only, kept, closes, fails, shows, drops)]
c7, c9, co, ck, cc, cf, cs, cd = fs
def calls(n):
    for i in range(n):
        assert c7(i, 1, 2, 3, 4, 5, 6) == c7(i, 1, 2, g=6, f=5, e=4, d=3) == (i + 6, (1, 2), (3, 4, 5))
        assert c9(i) == [i, 1, 2, 3, 4, 5, 6, 7, 8] and c9(i, h=0, b='b') == [i, 'b', 2, 3, 4, 5, 6, 0, 8]
        assert co(1, j=i) == (1, 2, 3, i) and co(1, 5, k=i, j=0) == (1, 5, i, 0) and co(j=1, a=i) == (i, 2, 3, 1)
        for bad in (lambda: co(1), lambda: co(1, 2, 3, j=1), lambda: co(j=1), lambda: co(1, j=1, a=2),
                    lambda: co(1, j=1, z=2), lambda: c7(1), lambda: c9(*range(10)), lambda: c7(1, 2, 3, 4, 5, 6, 7, 8)):
            assert raised(bad)[0] == 'TypeError'
        assert cc(i, 'b')() == (i, 'b') and cs(i) == [('a', i), ('b', 1)]
        assert raised(cf, i) == ('KeyError', repr((i, 1))) and cf(i, 0) == 0
        assert again(5) == 15 and both(6) == 21 and m.call(both, 3, b=1) == 7
        o = Noted()
        dead = Noted.dead
        assert cd(o) is None and cd(a=o, b=i) == i
        del o
        assert Noted.dead == dead + 1
calls(400)
assert [ck(i) for i in range(300)] == [(i + 1, True) for i in range(300)]
def swapped(a, b=1): return a, b
cw = Caller(None, swapped)
def old(a, b=1): return 'old', a, b
def new(a, c=5, *, k=6): return 'new', a, c, k
co = Caller(None, old)
for i in range(300): assert cw(i) == (i, 1) and co(i) == ('old', i, 1)
swapped.__defaults__ = (i,)
old.__code__, old.__defaults__, old.__kwdefaults__ = new.__code__, (7,), {'k': 8}
for i in range(300): assert cw(i) == (i, 299) and co(i) == ('new', i, 7, 8) and co(i, k=1, c=2) == ('new', i, 2, 1)
swapped.__defaults__ = None
old.__kwdefaults__ = None
for i in range(50): assert raised(cw, i)[0] == raised(co, i)[0] == 'TypeError' and cw(i, 2) == (i, 2)
def rec(a, b=0): return rec_c(a + 1)
rec_c = Caller(None, rec)
for i in range(3): assert raised(rec, 0)[0] == 'RecursionError' and cw(i, 2) == (i, 2)
";

const CONSTANTS_AND_STORES: &str = "
e = m.Echo()
for x in (), None, True, 5, ...:
    for f in (lambda v: v, lambda v: {'a': v}, lambda v: {v: v}, lambda v: [v], lambda v: tuple(v) if v == () else v):
        for _ in range(20):
            assert m.everlasting(f, x), (f, x)
def keys(n):
    for i in range(n):
        k = e[1, 2]
        assert k == (1, 2) and type(k) is tuple and e[()] == ()
        assert e[2:5] == slice(2, 5) and e[:, 0] == (slice(None), 0)
        assert e[..., None, True, 5] == (..., None, True, 5)
        assert e[i, 1] == (i, 1) and e[i:i + 1] == slice(i, i + 1)
        t = (i % 7, i % 3)
        s = slice(i % 5, None)
        assert e[t] is t and e[t] is t and e[s] is s and e[s] is s
        big = (i % 7, 'text', 2.5, 10 ** 20)
        assert e[big] is big and e[big, 1] == (big, 1)
def stores(n):
    for i in range(n):
        e[1, 2] = i + 20
        assert e.last == ((1, 2), i + 20)
        e[i] = 'v'
        assert e.last == (i, 'v')
        e[2:5] = v = [i]
        assert e.last[1] is v
        assert raised(put, 0, 13) == ('ValueError', 'unlucky') and e.last[1] is v
        del e[i, 0]
        assert e.last == ((i, 0), ...)
        e[0] = Noted()
        dead = Noted.dead
        e[0] = None
        assert Noted.dead == dead + 1
def put(k, v): e[k] = v
keys(400)
stores(400)
def pair(a, b): return a, b
def fixed(a=0): return 1, 2
def held(a, out=(3, 4)): return out
def nest(a): return (a, (a, 1)), 2
def owns(n):
    for i in range(n):
        assert m.own(pair, i, 2) == ('mine', 2) and m.own(nest, i) == ('mine', 2)
        assert m.own(fixed) == fixed() == (1, 2) and m.own(held, i) is held.__defaults__[0]
        o = Noted()
        dead = Noted.dead
        got = m.own(pair, 0, o)
        del o
        assert Noted.dead == dead and type(got[1]) is Noted
        del got
        assert Noted.dead == dead + 1
owns(400)
def leaf(a, b=1): return a - b
def only(a, *, k=3, j=4): return a + k * j
def quot(a, b): return a / b
class C:
    def __init__(self, v): self.v = v
    def get(self, d=0, e=0): return self.v + d - e
c = C(5)
def named(n):
    for i in range(n):
        assert m.call(leaf, i, b=2) == i - 2 and m.call(leaf, b=i, a=1) == 1 - i and m.call(leaf, i) == i - 1
        assert m.call(only, i) == i + 12 and m.call(only, i, j=1) == i + 3 and m.call(only, j=0, k=9, a=i) == i
        assert m.call(c.get, e=i) == 5 - i and m.call(c.get, i, e=1) == i + 4 and m.call(C.get, c, d=i) == 5 + i
        assert m.call(quot, i, b=2) == i / 2 and raised(lambda: m.call(quot, i, b=0))[0] == 'ZeroDivisionError'
        for bad in (lambda: m.call(leaf, i, z=1), lambda: m.call(leaf, i, a=1), lambda: m.call(leaf, b=1),
                    lambda: m.call(only, 1, 2), lambda: m.call(leaf, 1, 2, 3)):
            assert raised(bad)[0] == 'TypeError'
        x = m.call(pair, Num(i), b=Num(2))
        assert float(x[0]) == i and float(x[1]) == 2.0
named(400)
leaf.__defaults__ = (7,)
assert m.call(leaf, a=10) == m.call(leaf, 10) == 3
def lacks(n):
    a, r = Num(3), Row(2)
    for i in range(n):
        assert m.probe(a, 'nothing') == m.probe(r, 'nothing') == [0, 0, 0, 0]
        assert float(m.probe(a, 'half')[2][1]) == 1.5 and m.probe(Num(-1), 'half') == [0, 0, 0, 0]
        assert m.probe(Num(13), 'kind') == [ValueError] * 4 and m.probe(r, '__class__')[2] == (1, Row)
lacks(400)
";

const LISTS_THAT_C_READS_BY_MACROS: &str = "
def twice(x): return x * 2
def grows(l):
    def f(x):
        if x == 1: l.append(70)
        if x == 2: l[2] = 'new'
        if x == 70: del l[0]
        return x
    return f
def follows(n):
    for i in range(n):
        assert m.follow([i, 2.5, 'a'], twice) == [2 * i, 5.0, 'aa'] and m.follow((i, i), twice) == [2 * i] * 2
        assert m.follow([], twice) == m.follow((), twice) == [] and m.follow([[i]], twice) == [[i, i]]
        l = [i + 500, 1, 2, 3]
        assert m.follow(l, grows(l)) == [i + 500, 1, 2, 3, 70] and l == [1, 'new', 3, 70]
        l = [i + 500, 1, 2, 3]
        assert m.follow(l, twice) == m.follow(l, twice) == [2 * i + 1000, 2, 4, 6] and l[0] == i + 500
        l[0] = 'b'
        assert m.follow(l, twice)[0] == 'bb'
        dead = Noted.dead
        got = m.follow([Noted(), 1], id)
        assert Noted.dead == dead + 1 and got[1] == id(1)
        assert raised(m.follow, 5, twice)[0] == 'TypeError'
follows(400)
def holds(n):
    for i in range(n):
        l = [i, 'x', None]
        assert m.hold(l) == 3 and m.peek() == (i, 'x', None)
        l[1] = 'y'
        assert m.peek() == (i, 'y', None)
        l.append(i)
        assert m.peek() == (i, 'y', None, i)
        m.poke(0, 'c')
        assert l == ['c', 'y', None, i] and m.grow(9) == 5 and l[4] == 9
        l.clear()
        assert m.peek() == ()
        assert m.hold([i, Noted()]) == 2 and m.peek()[0] == i
        m.poke(0, 'c')
        assert m.grow(l) == 3 and m.peek()[0] == 'c' and m.peek()[2] is l
        dead = Noted.dead
        assert m.hold((i, i, i)) == 3 and Noted.dead == dead + 1
        m.start()
holds(400)
def stays(l, n):
    for i in range(n):
        l[0] = i
        assert m.hold(l) == 2 and m.peek() == (i, 'x')
        l[0] = -i
        assert m.peek() == (-i, 'x') and m.follow(l, str) == [str(-i), 'x']
stays([0, 'x'], 400)
m.start()
";

const BOUND_METHODS_AND_PARSED_KEYWORDS: &str = "
plus = Num(1.5).plus
item = Num(2.5).item
def bound(n):
    global plus
    own = Num(4.0).plus
    for i in range(n):
        assert plus(i, 2.0).item() == i + 3.5 and plus().item() == 1.5 and item() == 2.5
        assert own(1, 2, 3, 4, 5, 6, 7, 8).item() == 40.0
        assert own(1, 2, 3, 4, 5, 6, 7, 8, 9).item() == 49.0
        assert raised(plus, 'x') == ('TypeError', 'plus() of numbers')
        assert raised(item, 1)[0] == 'TypeError'
        try: own(None)
        except TypeError as e: assert str(e) == 'plus() of numbers'
        else: assert False
        if i % 100 == 99:
            plus = Num(0.5 + i).plus
            assert plus(1).item() == i + 1.5
            plus = Num(1.5).plus
bound(500)
def parses(n):
    for i in range(n):
        a = i + 2000
        assert m.parsed(a) == (a, None, 0.5, None)
        assert m.parsed(a, a + 1, 2.0, last='z') == (a, a + 1, 2.0, 'z')
        assert m.parsed(first=a, size=3, second=[i]) == (a, [i], 3.0, None)
        assert m.parsed(a, last=(a, i)) == (a, None, 0.5, (a, i))
        dead = Noted.dead
        got = m.parsed(Noted(), size=1.0, last=Noted())
        assert Noted.dead == dead
        got = None
        assert Noted.dead == dead + 2
        assert m.parsed(lambda x: m.parsed(x, last=i + 0.25), str(i), last=a + 0.5) == (
            (str(i), None, 0.5, i + 0.25), str(i), 0.5, a + 0.5)
        assert raised(m.parsed)[0] == raised(m.parsed, a, i, 'x')[0] == 'TypeError'
        assert raised(m.parsed, a, i, 1.0, 5)[0] == raised(lambda: m.parsed(a, first=i))[0] == 'TypeError'
        assert raised(lambda: m.parsed(a, thing=i))[0] == raised(m.parsed, lambda x: x.y)[0].replace(
            'AttributeError', 'TypeError') == 'TypeError'
parses(400)
deep = lambda n: m.parsed(lambda x: deep(x), n - 1, last=n) if n else 0
def depth(got):
    n = 0
    while got: got, n = got[0], n + 1
    return n
for i in range(20): assert depth(deep(40)) == 40
";

const DICTIONARIES_AND_SETS: &str = r#"
api = m.api
class Keyed:
    def __init__(self, n): self.n = n
    def __hash__(self): return self.n % 7
    def __eq__(self, o): return isinstance(o, Keyed) and o.n == self.n
class Bad:
    def __hash__(self): raise ValueError('no hash')
class Rude:
    def __hash__(self): return 5
    def __eq__(self, o): raise ValueError('no comparison')
def dicts(n):
    for i in range(n):
        d = {}
        key = ('k', i)
        for k, v in ((key, [i]), ('name', i + 1000), (i + 5000, 'v'), (i + 0.5, None), (Keyed(i), key)):
            assert api('dict_set', d, k, v) == 0
            assert api('dict_get', d, k) is v or v == i + 1000 == api('dict_get', d, k)
            assert api('dict_getwe', d, k) == v and api('dict_getref', d, k) == (1, v)
            assert api('dict_has', d, k) == 1 and api('dict_same', d, k)
        assert len(d) == 5 and api('dict_get', d, Keyed(i)) is key and api('dict_get', d, ('k', i)) == [i]
        assert api('dict_getstr', d, 'name') == i + 1000 and api('dict_getstr', d, 'nam') == 'nothing'
        assert api('dict_setstr', d, 'name', 'x') == 0 and d['name'] == 'x'
        assert api('dict_getwe', d, 'none') == api('dict_get', d, 'none') == 'nothing'
        assert api('dict_getref', d, 'none') == (0, None) and api('dict_has', d, 'none') == 0
        assert api('dict_default', d, 'new', key) is key and api('dict_default', d, 'new', 1) is key
        assert api('dict_pop', d, 'new') == (1, key) and api('dict_pop', d, 'new') == (0, None)
        assert api('dict_parts', d) == (list(d), list(d.values()), list(d.items())) == api('mapping_parts', d)
        assert api('dict_next', d) == list(d.items())
        assert api('dict_del', d, key) == 0 and key not in d and len(d) == 4
        try: api('dict_del', d, key)
        except KeyError as e: assert e.args == (key,)
        else: assert False
        assert api('dict_new', 'a', i, 'b', d) == {'a': i, 'b': d} and api('dict_new') == {}
dicts(300)
def refused(n):
    d, s = {1: 2, 5: 6}, {1, 5}
    for i in range(n):
        for f, name, rest in ((d, 'dict_getwe', ()), (d, 'dict_getref', ()), (d, 'dict_set', (1,)), (d, 'dict_del', ()),
                              (d, 'dict_has', ()), (d, 'dict_default', (1,)), (d, 'dict_pop', ()),
                              (d, 'get', ()), (d, 'set', (1,)), (d, 'del', ()), (s, 'set_add', ())):
            assert raised(api, name, f, [], *rest)[0] == 'TypeError', name
            assert raised(api, name, f, ('a', [i]), *rest)[0] == 'TypeError', name
            assert raised(api, name, f, Bad(), *rest) == ('ValueError', 'no hash'), name
            assert raised(api, name, f, Rude(), *rest) == ('ValueError', 'no comparison'), name
        assert api('dict_get', d, 'missing') == 'nothing'
        assert d == {1: 2, 5: 6} and s == {1, 5}
        assert raised(api, 'get', d, 'z') == ('KeyError', "'z'") and raised(api, 'del', d, 'z') == ('KeyError', "'z'")
        for x in ([], ('a', [i]), {}):
            assert raised(api, 'hash', x)[0] == 'TypeError'
        assert api('hash', 'word') == hash('word') and api('hash', (1, i)) == hash((1, i)) and api('hash', i) == hash(i)
        assert api('hash', Keyed(i)) == i % 7 and api('hash', 0.5 + i) == hash(0.5 + i)
        assert api('set_has', s, 1) == 1 and api('set_has', s, i + 9) == 0
        assert api('set_add', s, 'x') == 0 and 'x' in s and api('set_discard', s, 'x') == 1
        assert api('set_discard', s, 'x') == 0 and len(s) == 2
refused(100)
class Missing(dict):
    def __missing__(self, k): return 'missing', k
class Own(dict):
    def __getitem__(self, k): return 'own', k
    def __setitem__(self, k, v): dict.__setitem__(self, k, ('own', v))
    def __len__(self): return 77
def subclasses(n):
    for i in range(n):
        a, b = Missing(x=1), Own(x=1)
        assert api('get', a, 'x') == 1 and api('get', a, i) == ('missing', i) and api('dict_get', a, i) == 'nothing'
        assert api('get', b, 'x') == ('own', 'x') and api('dict_get', b, 'x') == 1
        assert api('set', b, 'y', i) == 0 and dict(b.items())['y'] == ('own', i)
        assert api('dict_set', b, 'y', i) == 0 and dict(b.items())['y'] == i
        assert api('size', b) == 77 and api('size', a) == 1 and api('size', 'word\u00e9') == 5
        assert raised(api, 'size', i)[0] == 'TypeError' and api('size', b'abc') == 3 and api('size', (i, 1)) == 2
        assert api('del', a, 'x') == 0 and not a
subclasses(200)
def replaced(n):
    for i in range(n):
        d = {k: Noted() for k in ('a', 'b', i, (i, i))}
        dead = Noted.dead
        seen = []
        got = api('dict_next', d, lambda k, v: (seen.append(k), type(v), k)[1:])
        assert seen == list(d) and all(v == (Noted, k) for k, v in d.items())
        assert [k for k, _ in got] == list(d) and Noted.dead == dead
        got = v = None
        assert Noted.dead == dead + 4
        class Late:
            def __del__(self): found.append(dict(d))
        found = []
        d = {'x': Late()}
        assert api('dict_set', d, 'x', i) == 0 and found == [{'x': i}]
        d = {'x': Late()}
        assert api('dict_del', d, 'x') == 0 and found[1:] == [{}]
        d = {}
replaced(200)
"#;

const METHODS_CALLS_AND_ATTRIBUTES: &str = r"
api = m.api
class Plain:
    kind = 'plain'
    def __init__(self, n=0): self.n = n
    def none(self): return self.n
    def one(self, a): return self.n, a
    def two(self, a, b): return self.n, a, b
    def more(self, *args, k=3, **kw): return args, k, kw
    @classmethod
    def made(cls, a): return cls.__name__, a
    @staticmethod
    def still(a): return 'still', a
    @property
    def asked(self): return self.shown
    def shown(self, *a): return 'shown', a
    def __call__(self, *a, **kw): return 'called', a, kw
class Child(Plain):
    def one(self, a): return 'child', super().one(a)
class Hooked:
    def __getattr__(self, name):
        if name.startswith('no'): raise AttributeError(name)
        return lambda *a: (name, a)
def methods(n):
    for i in range(n):
        a, b = Plain(i), Child(i)
        assert api('method', a, 'none') == i and api('method_o', a, 'one', 'x') == (i, 'x')
        assert api('method_o', b, 'one', i) == ('child', (i, i)) and api('method_oi', a, 'two', i) == (i, i, 7)
        assert api('method_t', a, 'two', i) == (i, i, 7) and api('method_o', a, 'two', (i, 2)) == (i, i, 2)
        assert api('method_o', a, 'one', [1]) == (i, [1]) and api('method_oi', a, 'more', i) == ((i, 7), 3, {})
        assert api('method_args', a, 'two', i, 'y') == (i, i, 'y') and api('method_args', a, 'one', (1, 2)) == (i, (1, 2))
        assert api('method_o', a, 'made', i) == ('Plain', i) and api('method_o', Child, 'made', i) == ('Child', i)
        assert api('method_o', a, 'still', i) == ('still', i) == api('method_args', a, 'still', i)
        assert api('method_o', a, 'asked', i) == ('shown', (i,)) and api('method', a, '__call__') == ('called', (), {})
        a.one = lambda x: ('shadow', x)
        assert api('method_o', a, 'one', i) == ('shadow', i) == api('method_args', a, 'one', i)
        assert api('method_o', Hooked(), 'any', i) == ('any', (i,))
        assert raised(api, 'method', Hooked(), 'none')[0] == raised(api, 'method', a, 'gone')[0] == 'AttributeError'
        assert raised(api, 'method', a, 'two')[0] == raised(api, 'method', a, 'n')[0] == 'TypeError'
        xs = [3, i, 1]
        assert api('method', xs, 'sort') is None and xs == sorted((3, i, 1)) and api('method_o', xs, 'append', 5) is None
        assert xs[-1] == 5 and api('method_o', 'a,b', 'split', ',') == ['a', 'b'] and api('method', 'a', 'upper') == 'A'
        assert api('method_args', {'k': i}, 'get', 'k') == i and api('method_args', {}, 'get', 'k', i) == i
        assert api('method', Num(1.5 + i), 'item') == i + 1.5 and api('method_oi', Num(1.0), 'plus', i).item() == i + 8.0
        assert raised(api, 'method', xs, 'gone')[0] == 'AttributeError'
methods(300)
def calls(n):
    for i in range(n):
        assert api('function', dict) == {} and api('function_o', add.__get__(i), 2) == i + 2
        assert api('function_o', add, (i, 2)) == i + 2 and api('function_o', Plain, i).n == i
        assert api('function_sid', lambda *a: a) == ('text', 5, 2.5) and api('call0', Plain).n == 0
        assert api('call', add, (i, 1), None) == i + 1 and api('call', Plain(), (i,), {'k': 1}) == ('called', (i,), {'k': 1})
        assert api('call1', str, i) == str(i) and api('call1', int, '12') == 12 and api('call1', list, 'ab') == ['a', 'b']
        assert api('call1', Num, i + 0.5).item() == i + 0.5 and api('call0', list) == [] and api('call1', type, i) is int
        assert api('call1', Child, i).one(1) == ('child', (i, 1)) and raised(api, 'call1', Num, 'x')[0] == 'TypeError'
        assert raised(api, 'call0', int.__add__)[0] == raised(api, 'call0', i)[0] == 'TypeError'
        assert raised(api, 'call1', int, 'x')[0] == 'ValueError'
        assert type(api('call1', Sub, i)) is Sub and api('call1', Sub, i).note == ('init', i)
        assert api('call1', Else, i) == [i] and raised(api, 'call1', Fails, i) == ('ValueError', str(i))
class Sub(m.Base):
    def __init__(self, v): self.note = 'init', v
class Else(m.Base):
    def __new__(cls, v): return [v]
    def __init__(self, v): raise AssertionError
class Fails(m.Base):
    def __init__(self, v): raise ValueError(v)
calls(300)
class Name(str):
    pass
def attributes(n):
    for i in range(n):
        a = Plain(i)
        for name in ('n', Name('n')):
            assert api('getattr', a, name) == i == api('getattrs', a, 'n')
            assert api('setattr', a, name, i + 1) == 0 and a.n == i + 1 and api('setattrs', a, 'n', i) == 0 and a.n == i
        assert api('setattr', a, 'fresh', [i]) == 0 and a.fresh == [i] and vars(a) == {'n': i, 'fresh': [i]}
        assert api('getattr', a, 'kind') == 'plain' and raised(api, 'setattr', a, 'asked', 1)[0] == 'AttributeError'
        assert raised(api, 'getattr', a, 'gone') == raised(api, 'getattrs', a, 'gone') == raised(lambda: a.gone)
        assert raised(api, 'getattr', a, 5)[0] == raised(api, 'setattr', a, 5, 1)[0] == 'TypeError'
attributes(300)
";

/// Dictionaries that `Py_BuildValue` makes, and lists that C writes to after
/// any number of calls that left them alone.
const BUILT_AND_LEFT_ALONE: &str = "
import sys
class Key:
    def __init__(self, n):
        self.n = n
    def __hash__(self):
        return hash(self.n)
    def __eq__(self, other):
        return self.n == getattr(other, 'n', other)
class Loud(Key):
    __hash__ = Key.__hash__
    def __eq__(self, other):
        raise ValueError('compared')
def wanted(a, b, c, d):
    return ({a: b, c: d}, {a: 7, 'x': b}, {},
            {5: c, 's': 'text', 't': (1, 2), 'l': [b], 'm': {a: d}, 'f': 0.5})
for turn in range(30):
    for a, c in (('a', 'c'), ('a', 'a'), (1, 2), (1, True), ('k', 1.5), (Key(1), 'z'),
                 (Key(1), Key(1)), ((1, 2), 3), (None, 5)):
        b, d = [turn], {'turn': turn}
        got = m.mapped(a, b, c, d)
        assert got == wanted(a, b, c, d), got
        assert list(got[0]) == list({a: b, c: d})
        assert got[0][c] is d and got[3]['l'][0] is b and got[3]['m'][a] is d
        got[0]['more'] = 1
        assert len(got[0]) == len({a, c}) + 1
    before = len(Key.__mro__), sys.getrefcount(b), sys.getrefcount(d)
    kind, text = raised(m.mapped, [], b, 'c', d)
    assert kind == 'TypeError' and 'unhashable' in text, text
    assert raised(m.mapped, Loud(1), b, Loud(1), d) == ('ValueError', 'compared')
    assert raised(m.unpaired, 'a') == ('SystemError', 'Bad dict format')
    assert before == (len(Key.__mro__), sys.getrefcount(b), sys.getrefcount(d))
def left_alone(n, size):
    l = [None] * size
    other = ['other', n]
    m.keep(l, other)
    assert m.hold(l) == size
    for turn in range(6):
        for _ in range(n):
            m.truth(None)
        m.poke(turn, 'C %d' % turn)
        assert l[turn] == 'C %d' % turn, (n, turn, l)
        for _ in range(n):
            m.truth(l is None)
        m.poke(turn, turn)
        for _ in range(n):
            m.truth(0)
        assert l.index(turn) == turn
        l[turn + 1] = 'here'
        for _ in range(n):
            m.truth(1)
        assert m.same(l, other) == (l, other)
        assert m.grow(n) == size + turn + 1 and l[-1] == n
        for _ in range(n):
            m.truth(1)
        m.poke(size + turn, [turn])
        assert sum(type(x) is list for x in l) == turn + 1, (n, turn, l)
        assert other == ['other', n]
for n in (*range(20), 50):
    left_alone(n, 8)
    left_alone(n, 700)
";

const LISTS_THAT_C_KEEPS: &str = "
def many_lists(turns, seed):
    state = seed
    def pick(n):
        nonlocal state
        state = (state * 1103515245 + 12345) & 0x7fffffff
        return (state >> 8) % n
    def value():
        k = pick(5)
        return (pick(9), pick(9) / 2, 'v%d' % pick(9), None, (pick(9),))[k]
    lists = [[value() for _ in range(n)] for n in (0, 1, 3, 4, 5, 9, 40)]
    twins = [list(l) for l in lists]
    m.keep(*lists)
    for turn in range(turns):
        i = pick(len(lists))
        l, t = lists[i], twins[i]
        what = pick(14)
        v = value()
        if what < 3 and t:
            at = pick(len(t))
            l[at] = v
            t[at] = v
        elif what == 3:
            l.append(v)
            t.append(v)
        elif what == 4 and t:
            assert l.pop() == t.pop()
        elif what == 5:
            at = pick(len(t) + 1)
            l.insert(at, v)
            t.insert(at, v)
        elif what == 6:
            l.reverse()
            t.reverse()
        elif what == 7 and pick(4) == 0:
            l[:] = [v, v]
            t[:] = [v, v]
        elif what == 8 and t:
            assert m.hold(l) == len(t)
            at = pick(len(t))
            m.poke(at, v)
            t[at] = v
        elif what == 9 and len(t) < 60:
            m.hold(l)
            assert m.grow(v) == len(t) + 1
            t.append(v)
        elif what == 10 and pick(3) == 0:
            lists[i] = l = [v] * pick(7)
            twins[i] = t = list(l)
            m.keep(*lists)
        elif what == 11:
            assert m.same(*lists) == tuple(twins)
        elif what == 12 and t:
            m.hold(l)
            l[0] = v
            t[0] = v
            m.poke(-1 + len(t), v)
            t[-1] = v
        assert l == t, (turn, what)
        j = pick(len(lists))
        assert m.hold(lists[j]) == len(twins[j]), (turn, what)
        assert m.peek() == tuple(twins[j]), (turn, what)
    assert lists == twins
    m.take()
for seed in range(5):
    many_lists(400, seed)

api = m.api
def kept_ones():
    # C keeps these, and reads them with no crossing of theirs in between.
    l, d = ['a', 'b'], {'a': 1}
    m.keep(l, d)
    l.append('c')
    assert api('kept') == [('a', 'b', 'c'), 1]
    l[0] = 'z'
    assert api('kept') == [('z', 'b', 'c'), 1]
    t = m.take()
    assert t[0] is l and l == ['z', 'b', 'c'] and t[1] is d
    # Changed before C is called again, and then handed back.
    for change in (lambda x: x.append('c'), lambda x: x.pop(), lambda x: x.clear(), lambda x: x.sort()):
        l, w = ['b', 'a'], ['b', 'a']
        m.keep(l)
        change(l); change(w)
        assert m.take() == (w,) and l == w
        m.keep(l)
        change(w); change(l) if l else l.append(change(w))
        m.take()
    # Changed, and then changed by C.
    l = [1, 2]
    m.keep(l)
    l.append(3)
    assert api('append', l, 4) == 0 and l == [1, 2, 3, 4]
    l = [1, 2]
    m.keep(l)
    l.insert(0, 0)
    assert api('insert', l, 1, 9) == 0 and l == [0, 9, 1, 2]
    l[1] = 5
    assert api('reverse', l) == 0 and l == [2, 1, 5, 0] and api('kept') == [(2, 1, 5, 0)]
    l[3] = 7
    assert api('sort', l) == 0 and l == [1, 2, 5, 7] and api('kept') == [(1, 2, 5, 7)]
    m.take()

class Turned:
    def __init__(self, n): self.n = n
    def __lt__(self, other): return self.n > other.n
class Bad:
    def __lt__(self, other): raise KeyError('bad')

def sorts():
    l = [Turned(i) for i in (2, 3, 1)]
    assert api('sort', l) == 0 and [x.n for x in l] == [3, 2, 1]
    assert raised(api, 'sort', [Bad(), Bad()]) == ('KeyError', repr('bad'))
    assert raised(api, 'sort', [1, 'a'])[0] == 'TypeError'
    assert raised(api, 'sort', (2, 1))[0] == 'SystemError'
    l = [3.5, 1, 2.5, True, 10**30, -1]
    assert api('sort', l) == 0 and l == [-1, 1, True, 2.5, 3.5, 10**30]
    m.keep(l)
    l.append(0)
    assert api('sort', l) == 0 and l[:2] == [-1, 0] and api('kept')[0][:2] == (-1, 0)
    m.take()

for _ in range(40):
    kept_ones()
    sorts()
# Many of them, some let go of and some changed.
held = [[i, 'x'] for i in range(1500)]
m.keep(*held)
for i in range(0, 1500, 7):
    held[i].append(i)
    held[i][0] = None
if api('kept')[:1000] != [tuple(x) for x in held[:1000]]:
    raise AssertionError
m.take()

def kept_and_let_go(turns, state):
    def pick(n):
        nonlocal state
        state = (state * 1103515245 + 12345) & 0x7fffffff
        return (state >> 8) % n
    pool = [[i] for i in range(24)]
    for turn in range(turns):
        some = [pool[pick(24)] for _ in range(pick(12))]
        if pick(3) == 0:
            m.keep(*some)
        for _ in range(pick(6)):
            o, v = pool[pick(24)], pick(50)
            o.append(v)
            if pick(9) == 0:
                o.clear()
        if pick(4) == 0:
            i = pick(24)
            pool[i] = list(pool[i])
        api('size', pool[pick(24)])
        have = api('kept')
        now = m.take()
        assert (now is None and not have) or have == [tuple(o) for o in now], turn
        if now is not None:
            m.keep(*now)
    m.take()
for seed in range(6):
    kept_and_let_go(300, seed)

def in_callbacks():
    # An argument, and what C kept, changed by the Python code that C calls.
    l, d, k = [1], {}, ['k']
    m.keep(k)
    for i in range(20):
        assert api('after', l, lambda: l.append(i)) == tuple(l)
        assert api('after', d, lambda: (k.append(i), k.append(i))) == 0
        api('after', l, lambda: k.append(api('kept')[0] == tuple(k)))
        assert k[-1] is True and api('kept') == [tuple(k)]
    m.take()
for _ in range(20):
    in_callbacks()

def deep():
    top = api('deep', 300)
    n = 0
    while top:
        d, s = top
        assert type(s) is set and not s
        s.add(n)
        top = d['l']
        n += 1
    assert n == 300
for _ in range(10):
    deep()
";

const CALLBACKS_OF_EVERY_SIGNATURE: &str = "
# Functions of many signatures, called by C and by Python alike.
import itertools
BODY = '''
def f(%s):
    t = 0
    for x in (1, 2): t += x
    return (t%s)
class C:
    def f(%s):
        t = 0
        for x in (1, 2): t += x
        return (t%s)
'''
def shapes():
    parts = (('', 'a, ', 'a, b=8, ', 'a, /, b, '), ('', '*args, ', '*, '), ('', 'k, ', 'k=9, b2=2, '), ('', '**kw'))
    for first, star, only, rest in itertools.product(*parts):
        if star == '*, ' and not only or only and not star:
            continue
        head = first + star + only + rest
        names = [n for n in ('a', 'b', 'args', 'k', 'b2', 'kw') if n in head.replace('=', ' ').replace(',', ' ').replace('*', ' ').split()]
        names = ''.join(', ' + n for n in names)
        d = {}
        body = BODY % (head, names, 'self, ' + head, ', self.n' + names)
        exec(body, d)
        yield head, d['f'], d['C']
CALLS = [((), {}), ((1,), {}), ((1, 2), {}), ((1, 2, 3, 4), {}), (tuple(range(12)), {}), ((1,), {'k': 5}), ((), {'a': 1}),
         ((), {'b': 1, 'a': 2}), ((1,), {'a': 2}), ((1,), {'z': 1, 'k': 2, 'y': 3}), ((1, 2), {'b': 3}), ((1, 2), {'k': 3, 'b2': 4}),
         ((1, 2, 3), {'k': 3, 'kw': 4, 'args': 5}), ((1, 2), {'self': 3, 'k': 1}), ((1, 2), {'k%d' % i: i for i in range(10)})]
def asked(f, a, k):
    try:
        return f(*a, **k)
    except TypeError as e:
        return str(e)
def through(f, a, k):
    try:
        return m.call(f, *a, **k)
    except TypeError as e:
        return str(e)
n = 0
for head, f, cls in shapes():
    o = cls()
    o.n = head
    for turn in range(70):
        for a, k in CALLS:
            if turn < 66 and (len(a) + len(k) + turn) % 3:
                continue
            w = asked(f, a, k)
            assert through(f, a, k) == w, (head, a, k)
            w = asked(o.f, a, k)
            assert through(o.f, a, k) == w, (head, a, k)
            n += 1
assert n > 10000

def keeps(*args, **kw):
    # What a call is given is its own.
    kw['seen'] = kw.get('seen', 0) + 1
    out.append((args, kw))
    return len(args)
out = []
o = Noted()
for i in range(400):
    assert m.call(keeps, o, i, k=i) == 2 and m.call(keeps) == 0
    (a, k), (b, j) = out
    assert a == (o, i) and k == {'k': i, 'seen': 1} and b == () and j == {'seen': 1} and k is not j
    out.clear()
def lets_go(*args, **kw):
    return None
Noted.dead = 0
for i in range(400):
    m.call(lets_go, Noted(), 1, k=Noted(), j=2)
    assert Noted.dead == 2 * i + 2
def deeper(n, *args, **kw):
    return (n, args, sorted(kw)) if n == 0 else m.call(deeper, n - 1, *args, n, **kw, **{'k%d' % n: n})
for i in range(100):
    assert m.call(deeper, 5) == (0, (5, 4, 3, 2, 1), ['k1', 'k2', 'k3', 'k4', 'k5'])
assert m.many(lambda *a, **k: (len(a), k), o) == ((1, {}), (19, {}), (0, {}))
";

const C_CALLS_OF_C_FUNCTIONS: &str = "
# C's own calls of an extension's functions and methods, against Python's
# calls of the same.
import gc
three = Num(3)
def outcome(f, *a, **k):
    try:
        return f(*a, **k)
    except Exception as e:
        return type(e).__name__, str(e)
def through(f, *a, **k): return outcome(m.call, f, *a, **k)
class Holder: pass
FUNCTIONS = [m.quick, m.named, m.parsed, m.truth, m.compared, three.item, three.plus, Num.item, Num.plus,
             m.Base.of(5).double, m.Base.double, m.Base.of, m.Base.half, m.Base.of(5).__twice__]
ARGUMENTS = [((), {}), ((1,), {}), ((three,), {}), ((three, Num(4)), {}), ((1, 2), {}), ((), {'k': 1}), ((1,), {'k': 1, 'j': 2}),
             ((m.Base.of(7),), {}), (('text',), {}), ((None,), {}), (tuple(range(30)), {}), ((1,), {})]
def plain(v):
    if isinstance(v, (Num, m.Base)):
        return type(v), v.item() if isinstance(v, Num) else v.double()
    return v
seen = 0
for f in FUNCTIONS:
    for a, k in ARGUMENTS:
        # (These don't look at a number's error.)
        if f in (m.Base.of, m.Base.half) and a[:1] != (1,):
            continue
        for _ in range(12):
            want, got = plain(outcome(f, *a, **k)), plain(through(f, *a, **k))
            # (An empty dictionary of keywords and none are the same to C.)
            assert want == got or f is m.named and not k, (f, a, k, want, got)
            seen += type(want) is not tuple
assert seen > 150, seen
for i in range(300):
    assert m.many(m.quick, i) == (((i,), {}), ((i,) * 19, {}), ((), {}))
    assert m.method(three, 'item') == 3
    assert m.method(three, 'plus', Num(i)).item() == 3 + i
    assert outcome(m.method, three, 'item', 1) == outcome(three.item, 1)
    assert outcome(m.method, three, 'missing')[0] == 'AttributeError'
    assert m.method([3, 1], 'index', 1) == 1
    assert m.call(m.call, m.quick, i, k=i) == ((i,), {'k': i})
    assert m.call(m.call, add, i, 1) == i + 1

# A subclass of an extension's class, and what an instance holds itself.
class Sub(m.Base):
    def half(self, n): return 'mine'
class Late(m.Base): pass
sub, late = Sub.of(6), Late.of(6)
for i in range(300):
    assert m.method(sub, 'double') == 12 and m.method(sub, 'half', 4) == 'mine'
    assert m.method(late, 'half', 4) == (2 if i < 150 else 'later')
    assert m.method(m.Base(4), 'half', 4) == 2
    if i == 149:
        Late.half = lambda self, n: 'later'

# An error keeps its traceback, and what it ends lets go of its arguments.
def boom(*a): raise ValueError(len(a))
Noted.dead = 0
for i in range(300):
    try:
        m.call(m.call, boom, Noted(), i)
    except ValueError as e:
        assert e.args == (2,) and e.__traceback__.tb_next.tb_frame.f_code is boom.__code__
gc.collect()
assert Noted.dead == 300, Noted.dead
del Holder
";

const KEYWORDS_OF_C_CALLS: &str = r#"
# The dictionary of a call's keywords, which the next call with the same names
# has again, unless somebody has it still or wrote in it.
import gc
Opts = m.Opts
class Weak: pass
class Sub(Opts): pass
class Own(Opts):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.own = kwargs
def outcome(f):
    try:
        return f()
    except Exception as e:
        return type(e).__name__, str(e)
def star(f, a, k): return f(*a, **k)
def forward(f, *a, **k): return f(*a, **k)
Noted.dead = 0
kept = []
for i in range(400):
    x = Noted()
    assert Opts(x, scale=2.5).parts() == (x, None, 2.5, None)
    assert Opts(i, second=x, scale=i).parts() == (i, x, float(i), None)
    assert Opts(first=x, keep=0, second=i).parts() == (x, i, 1.0, None)
    assert Opts(i).parts() == (i, None, 1.0, None) == star(Opts, (i,), {}).parts()
    assert star(Opts, (x,), {'second': i}).parts() == (x, i, 1.0, None)
    assert star(Opts, [i, x], {'scale': 0.5, 'keep': 1}).parts() == (i, x, 0.5, {'scale': 0.5, 'keep': 1})
    assert forward(Opts, i, second=x).parts() == (i, x, 1.0, None)
    # Kept by C, by Python, and by neither.
    o = Opts(i, second=i + 1, keep=1)
    kept.append(o)
    assert o.parts()[3] == {'second': i + 1, 'keep': 1}
    kept.append(m.named(i, k=i, j=x)[1])
    assert kept[-1] == {'k': i, 'j': x} and list(kept[-1]) == ['k', 'j']
    if len(kept) > 20:
        assert kept[0].parts()[3]['second'] == kept[0].parts()[0] + 1
        assert kept[1]['k'] == kept[0].parts()[0]
        del kept[:2]
    # Written in: the name is gone from the next call's.
    assert Opts(i, scale=1.5, keep=2).parts() == (i, None, 1.5, None)
    assert m.named(scale=1.5, keep=2)[1] == {'scale': 1.5, 'keep': 2}
    assert Opts(i, scale=1.5, keep=1).parts()[3] == {'scale': 1.5, 'keep': 1}
    # A call within a call, of the same names.
    assert m.parsed(lambda second: m.parsed(4, second=second, last=i), second=x, last=0) == ((4, x, 0.5, i), x, 0.5, 0)
    # Errors, each with its text, and the next call has what it's given.
    assert outcome(lambda: Opts(second=1)) == ('TypeError', "Opts() missing required argument 'first' (pos 1)")
    assert outcome(lambda: Opts(1, first=2)) == ('TypeError', "argument for Opts() given by name ('first') and position (1)")
    assert outcome(lambda: Opts(1, other=2)) == ('TypeError', "Opts() got an unexpected keyword argument 'other'")
    assert outcome(lambda: Opts(1, scale='x')) == ('TypeError', 'must be real number, not str')
    assert outcome(lambda: Opts(1, 2, 3))[0] == 'TypeError'
    assert Sub(i, scale=3).parts() == (i, None, 3.0, None) and type(Sub(i, scale=3)) is Sub
    own = Own(i, scale=3)
    assert own.parts() == (i, None, 3.0, None) and own.own == {'scale': 3}
    assert m.plain(i, b=2) == m.plain(i, 2) == m.plain(a=i, b=2)
    del o, own
    if i < 300:
        # What a call was given goes when the call's done.
        before = Noted.dead
        del x
        kept[-1]['j'] = None
        assert Noted.dead == before + 1, (i, before, Noted.dead)
x = None
kept.clear()
gc.collect()
assert Noted.dead == 400, Noted.dead
"#;

const ERRORS_THAT_C_CLEARS: &str = r"
# Errors that C clears are raised again, with nothing left of the time before.
class Ten:
    def __index__(self): return 10
class Bad:
    def __index__(self): raise TypeError('not today')
class Plain: pass
def text(v):
    try:
        m.api('index', v)
    except TypeError as e:
        assert e.__traceback__ is not None and e.__context__ is None and e.args == (str(e),)
        e.note = 1
        return str(e)
    return None
held = []
for i in range(300):
    for v in ([1, 2], (1,), 1.5, 2j, 'x', b'x', None, {}, slice(1)):
        assert m.api('indexes', v, i) == i
        assert text(v) == '\'%s\' object cannot be interpreted as an integer' % type(v).__name__
        assert m.api('indexes', v, 'no') == 'no'
    assert m.api('index', Ten()) == 10 and m.api('indexes', Ten(), 0) == 10
    assert text(Bad()) == 'not today' and m.api('indexes', Bad(), i) == i
    assert m.api('indexes', Plain(), i) == i and text(Plain()).startswith('\'')
    try:
        m.api('index', 'x')
    except TypeError as e:
        held.append(e)
    if i % 50 == 49:
        assert len(set(map(id, held))) == 50 and not hasattr(held[0], 'note')
        held.clear()
";

const STORES_ON_OBJECTS_OF_C: &str = r"
# An object whose memory its type made takes attributes as any other does: a
# function's that sets one, else its dictionary's.
def fails(kind, f, *args):
    try: f(*args)
    except kind as e: return str(e)
    raise AssertionError(args)
def fill(o, n):
    o.width = n
    o.word = 'w%d' % n
    return o.width, o.word
for n in range(400):
    o = m.Open()
    assert fill(o, n) == (n, 'w%d' % n) and o.fixed == n, n
o = m.Open()
fails(AttributeError, lambda: o.word)
o.word = 1; assert o.__dict__ == {'word': 1}
object.__setattr__(o, 'width', 7); object.__setattr__(o, 'more', [1])
assert (o.width, o.more) == (7, [1]) and sorted(o.__dict__) == ['more', 'word']
setattr(o, 'word', 2); assert getattr(o, 'word') == 2
assert m.api('generic_set', o, 'width', 9) == 0 and o.width == 9
assert m.api('generic_set', o, 'by_c', 'x') == 0 and o.by_c == 'x'
assert m.api('generic_set', o, 'by_c', None) == 0 and not hasattr(o, 'by_c')
object.__delattr__(o, 'more'); assert not hasattr(o, 'more')
del o.word; assert o.__dict__ == {}
fails(AttributeError, lambda: delattr(o, 'word')); fails(AttributeError, object.__delattr__, o, 'word')
assert fails(AttributeError, delattr, o, 'width') == 'a width stays'
fails(AttributeError, setattr, o, 'fixed', 1); fails(TypeError, setattr, o, 'width', 'x')
assert o.width == 9
kept = [m.Open() for _ in range(50)]
for k, x in enumerate(kept): x.at = k; x.width = -k
assert [x.at + x.width for x in kept] == [0] * 50
";

const ATTRIBUTES_BY_TEXT: &str = r"
# A type whose slots take an attribute's name as text, as f2py's do.
for make in (m.Fort, m.FortSub, m.FortSpec):
    for n in range(300):
        o = make()
        assert o.__doc__ == 'made by C' and o.__class__ is make
        o.__doc__ = 'my own'; o.width = n
        assert (o.__doc__, o.width, getattr(o, 'width')) == ('my own', n, n)
        setattr(o, 'width', -n); assert o.width == -n and hasattr(o, 'width')
        assert not hasattr(o, 'height') and getattr(o, 'height', 3) == 3
        del o.width; assert not hasattr(o, 'width')
    assert raised(delattr, o, 'width') == ('AttributeError', 'nothing to delete')
    assert raised(setattr, o, 'fixed', 1) == ('AttributeError', 'over-writing a routine')
    try: o.fixed = 1
    except AttributeError as e: assert str(e) == 'over-writing a routine'
    else: raise AssertionError
";

const SLOTS_OF_CLASSES_THAT_PYTHON_MAKES: &str = r"
# A class derived from `type`, or from a type of C's, has its base's slots.
TP_ALLOC, TP_CALL, TP_INIT, TP_NEW, TP_FREE = 47, 50, 60, 65, 74
class Meta(type): pass
class Named(Meta):
    def __new__(cls, *args): return super().__new__(cls, *args)
for cls in (Meta, Named):
    for slot in (TP_ALLOC, TP_CALL, TP_INIT, TP_NEW, TP_FREE):
        assert m.api('slot', cls, slot, type)[0] == 1, (cls, slot)
assert m.api('slot', Meta, TP_INIT, type) == (1, 1)
class C(metaclass=Named): pass
assert type(C) is Named and m.api('slot', C, TP_NEW, C) == (1, 1)
class B(m.Base): pass
assert m.api('slot', B, TP_NEW, m.Base)[0] == 1
# So has a type that C makes from a spec with no slots.
TP_GETATTRO, TP_SETATTRO, TP_DEALLOC, TP_TRAVERSE, TP_CLEAR = 58, 69, 52, 71, 51
Plain = m.api('spec_type', type)
for slot in (TP_ALLOC, TP_CALL, TP_INIT, TP_NEW, TP_FREE, TP_GETATTRO, TP_SETATTRO, TP_DEALLOC, TP_TRAVERSE, TP_CLEAR):
    assert m.api('slot', Plain, slot, type)[0] == 1, slot
class Named: a = 5
assert m.api('spec_type', type, '__name__') == 'type'
assert m.api('spec_type', Named.__class__, '__qualname__') == 'type'
";

const IMPORTS_FROM_C: &str = r#"
# `PyImport_ImportModuleLevelObject` is `__import__`: a submodule in the list
# of names is imported, whatever made the package's module, and its own error
# is the one that's raised.
import sys, os, tempfile, shutil, importlib, importlib.util, types
top = tempfile.mkdtemp()
def put(name, text):
    path = os.path.join(top, *name.split('/'))
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, 'w') as f: f.write(text)
put('cpk/__init__.py', 'plain = 1')
put('cpk/one.py', 'x = 1')
put('cpk/bad.py', 'raise RuntimeError("no luck")')
put('cpk/lost.py', 'import cpk_that_is_not_there')
put('cpk/sub/__init__.py', '')
put('cpk/sub/two.py', 'y = 2')
sys.path.insert(0, top)
importlib.invalidate_caches()
def imp(name, g=None, names=None, level=0): return m.api('import', (name, g, names), level)
def fails(kind, *args):
    try: imp(*args)
    except kind as e: return str(e)
    raise AssertionError(args)
def forget():
    for k in [k for k in sys.modules if k.split('.')[0] == 'cpk']: del sys.modules[k]
def by_hand():
    spec = importlib.util.find_spec('cpk')
    mod = importlib.util.module_from_spec(spec)
    sys.modules['cpk'] = mod
    spec.loader.exec_module(mod)
try:
    for make in (lambda: importlib.import_module('cpk'), lambda: __import__('cpk'), by_hand):
        forget(); make()
        inside = {'__package__': 'cpk', '__name__': 'cpk.other'}
        pk = imp('', inside, ('one', 'plain'), 1)
        assert pk is sys.modules['cpk'] and pk.one.x == 1 and 'cpk.one' in sys.modules
        assert imp('cpk.sub', None, ['two']).two.y == 2 and imp('cpk.sub') is pk
        assert imp('sub.two', inside, None, 1) is pk.sub and imp('sub.two', inside, ('y',), 1).y == 2
        assert imp('cpk', None, ('nothing', 'one')) is pk and not hasattr(pk, 'nothing')
        assert fails(RuntimeError, 'cpk', None, ('bad',)) == 'no luck'
        assert 'cpk_that_is_not_there' in fails(ModuleNotFoundError, 'cpk', None, ('lost',))
        assert fails(ModuleNotFoundError, 'cpk.none') == "No module named 'cpk.none'"
        fails(ImportError, 'x', {'__package__': 'cpk', '__name__': 'cpk.other'}, None, 3)
    fails(ValueError, ''); fails(ValueError, 'cpk', None, None, -1); fails(KeyError, 'x', None, None, 1)
    fails(TypeError, 3)
    assert imp('os.path') is os and imp('os.path', None, ('join',)) is os.path
finally:
    sys.path.remove(top); shutil.rmtree(top)
"#;

const CAPSULES: &str = "
# A capsule is one object for as long as Python has it, however often it goes
# to C and back, and ends once, with what it holds.
Noted.dead = 0
ended = m.api('capsule')
kept = []
for i in range(300):
    held = Noted()
    c = m.api('capsule', held)
    assert m.call(m.quick, c)[0][0] is c and m.api('in_capsule', c) is held
    assert repr(c).startswith('<capsule object') and 'values.kept' in repr(c), repr(c)
    del held
    assert Noted.dead == i - len(kept)
    if i % 10 == 0:
        kept.append(c)
    del c
    assert Noted.dead == i + 1 - len(kept)
# (One that C alone holds between two visits to Python is another each time.)
assert m.api('capsule') - ended == 270
for c in kept:
    assert isinstance(m.api('in_capsule', c), Noted)
del c
kept.clear()
assert m.api('capsule') - ended == 300 and Noted.dead == 300
try:
    m.api('in_capsule', 5)
except ValueError:
    pass
else:
    raise AssertionError('not a capsule')
";

const STAR_CALLS_INTO_C: &str = "
import gc
# Star calls of an extension's functions, methods and callable objects, as
# loops run them, against the plain calls of the same arguments.
def star(f, a): return f(*a)
def both(f, a, k): return f(*a, **k)
def forward(f, *args, **kwargs): return f(*args, **kwargs)
def more(f, a, k): return f(1, *a, z=3, **k)
three = Num(3)
def answer(f, *args):
    try:
        return f(*args)
    except Exception as e:
        return type(e).__name__, str(e)
for i in range(400):
    assert star(m.quick, ()) == ((), {})
    assert star(m.quick, (i, 'a')) == ((i, 'a'), {})
    assert star(m.quick, [i, 'a']) == ((i, 'a'), {})
    assert star(m.quick, iter([i])) == ((i,), {})
    assert star(m.quick, range(40)) == (tuple(range(40)), {})
    assert star(m.quick, tuple(range(40))) == (tuple(range(40)), {})
    assert both(m.quick, (i,), {}) == ((i,), {})
    assert both(m.quick, (i,), {'k': i, 'm': 2}) == ((i,), {'k': i, 'm': 2})
    assert both(m.named, (i,), {'k': i, 'm': 2}) == ((i,), {'k': i, 'm': 2})
    assert both(m.named, (i,), {}) in (((i,), None), ((i,), {}))
    assert forward(m.quick, i, 2, k=i) == ((i, 2), {'k': i})
    assert forward(m.quick, i) == ((i,), {})
    assert forward(m.named, i, x=i) == ((i,), {'x': i})
    assert more(m.quick, (2,), {'k': 5}) == ((1, 2), {'z': 3, 'k': 5})
    assert forward(m.call, m.quick, i, k=1) == ((i,), {'k': 1})
    assert star(three.plus, (Num(i),)).item() == three.plus(Num(i)).item()
    assert star(Num.plus, (three, Num(i))).item() == 3 + i
    assert star(three.item, ()) == 3
    assert answer(star, three.item, (1,)) == answer(three.item, 1)
    assert answer(both, three.plus, (three,), {'k': 1})[0] == 'TypeError'
    assert answer(star, three.plus, 5)[0] == 'TypeError'
    assert answer(both, m.quick, (1,), {1: 2})[0] == 'TypeError'
    assert answer(more, m.quick, (1,), {'z': 2})[0] == 'TypeError'

# What C calls back changes the list and the dictionary of the call.
def swap(*args, **kwargs):
    items.clear()
    held.clear()
    return args, kwargs
def held_call(f, **kwargs):
    global held
    held = kwargs
    return f(swap, *items, **kwargs)
for i in range(300):
    items = [Noted(), str(i), [i]]
    a, k = held_call(m.call, x=str(i) * 2, y=(i,))
    assert a[1:] == (str(i), [i]) and k == {'x': str(i) * 2, 'y': (i,)}, (a, k)
    del a, k
assert Noted.dead == 300, Noted.dead

# The arguments go when the call is over, whatever it ends in.
def boom(*args, **kwargs): raise ValueError(len(args), sorted(kwargs))
def failing(n):
    for i in range(n):
        try:
            m.call(boom, *(Noted(), i), **{'k': Noted()})
        except ValueError as e:
            assert e.args == (2, ['k'])
        else:
            assert 0
Noted.dead = 0
failing(300)
gc.collect()
assert Noted.dead == 600, Noted.dead

# Deleted keywords, and a frame that the callee looks at.
def gone(f, *args, **kwargs):
    del kwargs
    return f(*args, **kwargs)
import sys
def looks(*args): return sys._getframe(1).f_code.co_name, sys._getframe(1).f_locals['a']
def looked(f, a): return f(looks, *a)
for i in range(200):
    assert answer(gone, m.quick, i)[0] == 'UnboundLocalError'
    assert looked(m.call, (i,)) == ('looked', (i,))
";

const METHODS_AND_CLASSES_OF_THE_EXTENSIONS_OWN: &str = "
api = m.api
Base, Made, MadeSub = m.Base, m.Made, m.MadeSub
def kinds():
    d = Base.__dict__
    assert type(d['of']).__name__ == 'classmethod_descriptor' and type(d['double']).__name__ == 'method_descriptor'
    assert type(d['half']).__name__ == 'staticmethod'
    assert type(Base.of) is type(Base.half) is type(len) is type(Base.of(1).double)
    b = Base.of(7)
    assert Base.of.__doc__ == b.of.__doc__ == 'of(n)' + chr(10) * 2 + 'One with a number.'
    assert b.__twice__.__doc__ == Base.__twice__.__doc__ == 'Twice the number.'
    assert b.half.__doc__ == Base.half.__doc__ == 'Half of a number.' and b.double.__doc__ is Base.double.__doc__ is None
    class Sub(Base): pass
    assert type(Sub.of(3)) is Sub and Sub.of(3).__twice__() == 6 and Sub.half(9) == b.half(9) == 4
kinds()
def reads(n):
    # A method of C's with such a name is read, and called later.
    b, t = Base.of(4), 0
    for i in range(n):
        f = b.__twice__
        t += f() + b.__twice__() + len(f.__name__)
        assert getattr(b, '__twice__', None) and hasattr(b, '__twice__') and not hasattr(b, '__thrice__')
    return t
assert reads(3000) == 3000 * 25
class Own(Base):
    def __twice__(self): return 'own'
assert [x.__twice__() for x in (Base.of(1), Own.of(1), Base.of(2))] == [2, 'own', 4]

class Told(Made):
    said = 0
    def __init__(self, *args): Told.said += 1
class Quiet(Made): pass
class Else(Made):
    def __init__(self, *args): raise ValueError('else')
def classes(n):
    # Classes with a metaclass of C's as keys, and one that makes others'.
    names = {Made: 'made', MadeSub: 'sub', Told: 'told', Num: 'num', int: 'int'}
    for i in range(n):
        assert api('dict_get', names, Made) == 'made' and api('dict_get', names, MadeSub) == 'sub'
        assert api('dict_get', names, Told) == 'told' and api('dict_get', names, Quiet) == 'nothing'
        assert api('dict_get', names, Num) == 'num' and names[MadeSub] == 'sub' and Quiet not in names
        assert type(Made()) is type(api('call0', Made)) is MadeSub and type(Made(Quiet)) is Quiet
        assert type(api('call1', Made, Told)) is Told and Told.said == i * 2 + 1
        assert type(Made(Told)) is Told and Told.said == i * 2 + 2
        assert raised(Made, Else) == raised(api, 'call1', Made, Else) == ('ValueError', 'else')
        for a, b, yes in ((Made, Made, 1), (MadeSub, Made, 1), (Made, MadeSub, 0), (Told, Made, 1), (Told, MadeSub, 0),
                          (Num, Made, 0), (Made, object, 1), (Made, int, 0), (type(Made), type, 1), (int, Made, 0)):
            assert api('subtype', a, b) is bool(yes), (a, b)
classes(300)
for _ in range(300):
    # Classes made and let go of, perhaps at the same address.
    class A(Made): pass
    class B(MadeSub if _ < 0 else Made): pass
    assert api('subtype', A, Made) and not api('subtype', A, B) and not api('subtype', B, MadeSub)
    del A, B
";

/// Trace functions in C, calls that wait for the main thread, signals that C
/// code looks for, and a copy of a context.
const WHAT_C_IS_TOLD_AND_ASKS_FOR: &str = "
import _values as m
import contextvars, signal, sys

def add(a, b):
    c = a + b
    return c

def fails():
    raise KeyError('k')

def outer():
    try:
        fails()
    except KeyError:
        pass
    return add(1, 2)

def traced(kind, f):
    log = []
    result = m.api(kind, log, f)
    assert sys.gettrace() is None and sys.getprofile() is None
    return result, log

first = outer.__code__.co_firstlineno
for _ in range(60):
    result, log = traced('traced', outer)
    assert result == 3
    here = [(w, line - first) for w, name, line, v in log if name == 'outer']
    assert here[0] == (0, 0) and here[-1] == (3, 5), here
    assert (1, 2) in here and [x for w, x in here if w == 2] == [1, 2, 3, 4, 5], here
    inner = [(w, v) for w, name, line, v in log if name == 'add']
    assert inner == [(0, None), (2, None), (2, None), (3, 3)], inner
    kinds = [v[0] for w, name, line, v in log if w == 1]
    assert kinds == [KeyError, KeyError], kinds
    result, log = traced('profiled', outer)
    assert result == 3
    assert [(w, name, v) for w, name, line, v in log] == [
        (0, 'outer', None), (0, 'fails', None), (3, 'fails', 'NULL'),
        (0, 'add', None), (3, 'add', 3), (3, 'outer', 3)], log

def inside(n):
    return inside(n - 1) if n else m.api('frames')
line = inside.__code__.co_firstlineno + 1
for n in list(range(5)) * 20:
    frames = m.api('frames')
    assert frames[0][0] == '<module>' and frames[0][2], frames
    deeper = inside(n)
    assert deeper[:n + 1] == [('inside', line, True)] * (n + 1), deeper
    assert len(deeper) == len(frames) + n + 1

def refuse():
    return 'refuse'

for kind in 'traced', 'profiled':
    try:
        traced(kind, refuse)
    except LookupError as e:
        assert str(e) == 'refused'
    else:
        assert False
    assert sys.gettrace() is None and sys.getprofile() is None

try:
    before = signal.signal(signal.SIGINT, signal.default_int_handler)
except ValueError:
    before = None
if before is not None:
    # (On the main thread.)
    calls = []
    assert m.api('pending', lambda: calls.append(1))
    m.api('make_pending')
    assert calls == [1]
    assert m.api('pending', lambda: calls.append(2))
    for i in range(100000):
        if len(calls) == 2:
            break
    assert calls == [1, 2]
    try:
        m.api('pending', lambda: 1 / 0)
        m.api('make_pending')
        for i in range(100000):
            pass
    except ZeroDivisionError:
        pass
    else:
        assert False

    seen = []
    def handler(number, frame):
        seen.append(number)
        raise InterruptedError(number)
    signal.signal(signal.SIGINT, handler)
    def interrupted():
        signal.raise_signal(signal.SIGINT)
        return m.api('signals', 10)
    for n in range(1, 60):
        try:
            interrupted()
        except InterruptedError:
            assert len(seen) == n
        else:
            assert False
    signal.signal(signal.SIGINT, before)
assert m.api('signals', 10) == 10

var = contextvars.ContextVar('var')
ctx = contextvars.Context()
ctx.run(var.set, 5)
copy = m.api('context_copy', ctx)
assert type(copy) is contextvars.Context and copy is not ctx and copy[var] == 5
ctx.run(var.set, 6)
assert copy[var] == 5
try:
    m.api('context_copy', 3)
except (TypeError, SystemError):
    pass
else:
    assert False
";

/// A sequence of C's, read by index: all of it at once, by an iterator that
/// something else has, and up to an item that fails.
const ALL_OF_A_SEQUENCE: &str = "
import _values as m
Row, Num = m.Row, m.Num

def value(x):
    return [float(repr(i).strip('Num()')) for i in x]

def raised(f, *args):
    try:
        return f(*args)
    except ValueError as e:
        return str(e)

def all_of_it():
    for n in range(14):
        want = [float(i) for i in range(n)]
        r = Row(n)
        assert value(list(r)) == value(tuple(r)) == value([*r]) == want
        assert value(sorted(r, key=repr)) == value(sorted(list(r), key=repr))
        assert len(set(map(repr, list(r)))) == n
        assert value(list(iter(r))) == want
        it = iter(r)
        if n:
            assert value([next(it)]) == [0.0]
        assert value(list(it)) == want[1:]
        assert list(it) == [] and next(it, 'end') == 'end'
        first, *rest = r if n else [Num(0.0)]
        assert value(rest) == want[1:]
        grown = [None]
        grown.extend(r)
        assert value(grown[1:]) == want
    for f in list, tuple, sorted, set:
        assert raised(f, Row(15)) == 'unlucky'
    it = iter(Row(15))
    assert raised(list, it) == 'unlucky'
    assert raised(next, it) == 'unlucky'

for _ in range(300):
    all_of_it()
";

/// Lists and tuples in an argument that nothing else refers to, which C may
/// keep, change, or give back.
const FRESH_ONES_IN_FRESH_ONES: &str = "
import gc
api = m.api
box = []
for i in range(300):
    n = i % 5 + 1
    # Kept by C, and read again after the call.
    kept = m.keep([[i, 2.5], (i, [i + 1]), [[[i]] * 2] * n, {'a': [i]}, []])
    want = [[i, 2.5], (i, [i + 1]), [[[i]] * 2] * n, {'a': [i]}, []]
    got = m.follow([[i, 2.5], (i, [i + 1]), [[[i]] * 2] * n, {'a': [i]}, []], lambda x: x)
    assert got == want, got
    # Python has them from here on, as lists like any other.
    a, b, c, d, e = got
    a.append(1)
    b[1].append(2)
    c[0][0].append(3)
    e.append(a)
    assert got == [[i, 2.5, 1], (i, [i + 1, 2]), [[[i, 3], [i, 3]]] * n, {'a': [i]}, [[i, 2.5, 1]]], got
    assert e[0] is a and c[0] is c[-1] and c[0][0] is c[0][1]
    # One that has another reference is that one.
    x = [i]
    assert m.follow([x, (x,), [x]], lambda y: y if y is x else y[0]) == [x] * 3
    assert all(y is x for y in m.follow([x, (x,), [x]], lambda y: y if y is x else y[0]))
    # Python code changes one that C goes on reading.
    box.clear()
    def f(y):
        box.append(y)
        box[0].append(len(box))
        return list(y) if isinstance(y, list) else y
    assert m.follow([[i], [i, i], 7], f) == [[i, 1], [i, i], 7] and box == [[i, 1, 2, 3], [i, i], 7]
nan, big = float('nan'), 10 ** 12
same = lambda: [x is y for x, y in zip(*[iter(m.follow([nan, nan, None, None, 5, 5, True, True], lambda x: x))] * 2)]
assert same() == [True] * 4
assert m.follow([[2.5, big, 10 ** 30, -0.0, 7, None, False, 'a', b'b', 1j]], repr) == [
    repr([2.5, big, 10 ** 30, -0.0, 7, None, False, 'a', b'b', 1j])]
gc.collect()
m.keep(None)
deep = [1]
for _ in range(100):
    deep = [deep]
def depth(x):
    n = 0
    while isinstance(x, list):
        x, n = x[0], n + 1
    return n
assert m.follow([deep], depth) == [101] == m.follow([eval('[' * 80 + '1' + ']' * 80)], lambda x: depth(x) + 21)
";

/// What a dictionary holds under a class, asked again after each kind of
/// change.
const CLASSES_AS_KEYS: &str = "
api = m.api
class Alike(type):
    def __hash__(self): return 1
    def __eq__(self, other): return True
class A: pass
class B: pass
class Any(metaclass=Alike): pass
d = {A: [1], int: 2}
get = lambda k: api('dict_get', d, k)
for r in range(3):
    assert get(B) == 'nothing'
    assert get(A) is d[A] and get(int) == 2
    d[B] = B
    assert get(B) is B
    d[A] = x = object()
    assert get(A) is x and get(A) is x
    del d[B]
    assert get(B) == 'nothing' == get(B)
    api('dict_set', d, B, 5)
    assert get(B) == 5 == get(B)
    api('dict_del', d, B)
    assert get(B) == 'nothing'
    d.update({B: 7})
    assert get(B) == 7
    d.clear()
    assert get(A) == 'nothing'
    d.update({A: [1], int: 2})
for i in range(1000):
    e = {A: i, B: [i]}
    at = lambda k: api('dict_get', e, k)
    assert at(A) == i and at(B) == [i] and at(A) == i
    if i % 2:
        e[A] = -i
    else:
        e.pop(A)
    assert at(A) == (-i if i % 2 else 'nothing')
e = {Any: 1}
assert api('dict_get', e, A) == 'nothing' and api('dict_get', e, Any) == 1
# A list there that Python writes in between two questions.
l = [1]
e = {A: l}
for i in range(5):
    assert api('dict_get', e, A) is l
    l.append(i)
    assert api('dict_items_of', e, A) == tuple(l) == api('dict_items_of', e, A)
# Tuples of them, made anew for each question.
class Cased(type):
    def __eq__(self, other): return self.__name__.lower() == getattr(other, '__name__', '').lower()
    def __hash__(self): return hash(self.__name__.lower())
class Up(metaclass=Cased): pass
class UP(metaclass=Cased): pass
class Unhashable(type):
    __hash__ = None
class Un(metaclass=Unhashable): pass
kinds = [A, B, int, str, m.Num, type, Alike, None]
e = {(a, b): (i, j) for i, a in enumerate(kinds) for j, b in enumerate(kinds)}
e[Up, A] = 'up'
for r in range(3):
    for i, a in enumerate(kinds):
        for j, b in enumerate(kinds):
            assert api('dict_get', e, (a, b)) == (i, j) == api('dict_getref', e, (a, b))[1]
            assert api('dict_has', e, (a, b)) and not api('dict_has', e, (a, b, a))
    assert api('dict_get', e, (float, A)) == 'nothing' == api('dict_get', e, (A, float))
    assert api('dict_get', e, (UP, A)) == 'up' == api('dict_get', e, (Up, A))
    assert api('dict_get', e, (Any, A)) == 'nothing'
s = set(e)
assert api('set_has', s, (B, m.Num)) and api('set_has', s, (UP, A)) and not api('set_has', s, (float, A))
try:
    api('dict_getwe', e, (Un, A))
    raise SystemExit('no error')
except TypeError as x:
    assert 'unhashable type' in str(x), x
";

/// A list that changes while C reads it, and types whose bases change.
const WHAT_CHANGES_WHILE_C_ASKS: &str = "
import random
api = m.api
class Noted:
    pass

def model(l, f):
    out, i = [], 0
    while i < len(l):
        out.append(f(l[i]))
        i += 1
    return out

def changer(l, seed, held):
    r = random.Random(seed)
    def f(x):
        k = r.randrange(14)
        if k == 0 and len(l) < 60: l.append(seed)
        elif k == 1: l[r.randrange(len(l))] = r.random()
        elif k == 2 and len(l) > 1: l.pop()
        elif k == 3: l[0] = l[0]
        elif k == 4: l.reverse()
        elif k == 5 and len(l) < 60: l[1:2] = ['a', None]
        elif k == 6: list(l)
        elif k == 7: held(l, r)
        elif k == 8: l.sort(key=str)
        return repr(x)
    return f

def changing():
    def by_c(l, r):
        m.poke(r.randrange(len(l)), r.randrange(1000))
    def by_hand(l, r):
        i = r.randrange(len(l)); l[i] = r.randrange(1000)
    def neither(l, r):
        r.randrange(len(l)); r.randrange(1000)
    for seed in range(600):
        n = seed % 23 + 1
        a, b = [seed * i for i in range(n)], [seed * i for i in range(n)]
        if seed % 3 == 0:
            m.hold(a)
            got = m.follow(a, changer(a, seed, by_c))
            want = model(b, changer(b, seed, by_hand))
        else:
            got = m.follow(a, changer(a, seed, neither))
            want = model(b, changer(b, seed, neither))
        assert got == want, (seed, got, want)
        assert a == b, seed
        if seed % 5 == 0:
            a.append(1)
            assert api('astuple', a) == tuple(a)
    m.start()

def in_step():
    # Two lists at once, one of which C keeps.
    l, k = [1, 2, 3], [4, 5, 6]
    m.hold(k)
    def f(x):
        k.append(x)
        l[-1] = len(k)
        return m.follow(k, str)
    assert m.follow(l, f) == [['4', '5', '6', '1'], ['4', '5', '6', '1', '2'], ['4', '5', '6', '1', '2', '5']]
    assert m.peek() == (4, 5, 6, 1, 2, 5)
    m.start()

def written_by_c_first():
    for n in 1, 3, 64, 65, 500:
        l, seen = [0] * n, []
        put = lambda x, f: api('put_call', l, x, f)
        see = lambda: seen.append(l[0])
        def then_by_both():
            put(7, None)
            see()
            l[0] += 1
            see()
        def again():
            see()
            l[0] = 9
            put(10, see)
            l.append(11)
        put(5, see)
        put(6, then_by_both)
        see()
        put(8, again)
        see()
        held = [l]
        put(1, lambda: seen.append(held[0][0]))
        assert seen == [5, 7, 8, 8, 8, 10, 10, 1], (n, seen)
        assert l == [1] + [0] * (n - 1) + [11]
    # One that C reads by macros after Python wrote in it.
    l = [1, 2]
    m.hold(l)
    def f(x):
        l[0] += 1
        return m.peek()
    assert m.follow([0, 0, 0], f) == [(2, 2), (3, 2), (4, 2)]
    m.start()

def appended_by_c():
    r = random.Random(7)
    for n in 0, 1, 5, 60, 70, 400:
        for keep in False, True:
            l = [f'{i}' for i in range(n)]
            want = list(l)
            new = tuple([i, f'x{i}', [i], 0.5, None][i % 5] for i in range(150))
            if keep:
                m.hold(l)
            at = iter(new)
            def f():
                want.append(next(at))
                assert l[-1:] == want[-1:] and len(l) == len(want), (n, keep, l, want)
                k = r.randrange(9)
                if k == 0:
                    l[0] = want[0] = r.random()
                elif k == 1:
                    l.append(k), want.append(k)
                elif k == 2 and len(l) > 1:
                    del l[-1], want[-1]
                elif k == 3:
                    l.reverse(), want.reverse()
                elif k == 4:
                    assert l == want
                elif k == 5:
                    m.follow([l], len)
            api('append_call', l, new, f)
            assert l == want and api('astuple', l) == tuple(want)
    m.start()

def lineage():
    class A: pass
    class B(A): pass
    class C: pass
    class D(B, C): pass
    class L(list): pass
    sub = lambda a, b: api('subtype', a, b)
    kinds = [A, B, C, D, L, list, dict, str, object, int, bool, m.Row, m.Num, type]
    for _ in range(3):
        for a in kinds:
            for b in kinds:
                assert sub(a, b) == issubclass(a, b), (a, b)
    B.__bases__ = (C,)
    for _ in range(3):
        for a in kinds:
            for b in kinds:
                assert sub(a, b) == issubclass(a, b), (a, b)
    B.__bases__ = (A,)
    assert sub(D, A) and sub(B, A) and not sub(B, C)
    for i in range(400):
        T = type('T%d' % i, (A if i % 2 else C,), {})
        assert (sub(T, A), sub(T, C), sub(T, object)) == (i % 2, 1 - i % 2, 1)

changing()
in_step()
written_by_c_first()
appended_by_c()
lineage()
";

/// Lists that only a list has that only a dictionary has: C finds them there.
const LISTS_IN_A_LIST_THAT_A_DICTIONARY_KEEPS: &str = "
api = m.api
def idle(n=150):
    for _ in range(n):
        api('hash', 1)

def pages(count=40, size=64):
    return [[None] * size if i % 3 else None for i in range(count)]
def made(**k):
    d = api('dict_new', 'pages', pages(**k), 'other', [[1, 2]])
    m.keep(d)
    api('lent', d, 'pages')
    idle()
    return d

def written_through_the_outer():
    d, w = made(), pages()
    for turn in range(400):
        i, j = turn * 7 % 40, turn * 5 % 64
        i += i % 3 == 0
        i -= 2 * (i >= 40)
        old = api('page_set', d, ('pages', i, j), turn)
        assert old == w[i][j], (turn, old, w[i][j])
        w[i][j] = turn
        assert d['pages'][i][j] == turn
        if turn % 50 == 0:
            idle()
            assert d['pages'] == w
        if turn % 60 == 1:
            # Nothing of C's ran since: the VM's own writes.
            d['pages'][i][0] = w[i][0] = 'vm'
            assert api('page_get', d, ('pages', i, 0)) == 'vm'
    assert d['pages'] == w
    m.take()

def kept_by_c():
    d = made()
    page = d['pages'][4]
    api('page_keep', d, ('pages', 4, 0))
    idle()
    for turn in range(200):
        api('page_write', None, ('pages', 0, turn % 64), turn)
        assert page[turn % 64] == turn == d['pages'][4][turn % 64], turn
        if turn % 40 == 0:
            idle(70)
    # The outer list has another one, and C the old one still.
    d['pages'][4] = [0] * 64
    idle()
    api('page_write', None, ('pages', 0, 1), 'late')
    assert page[1] == 'late' and d['pages'][4][1] == 0
    assert api('page_get', d, ('pages', 4, 1)) == 0
    api('page_drop', None, ('pages', 0, 0))
    idle()
    page.append(1)
    assert len(page) == 65 and page[1] == 'late'
    m.take()

def changed_by_the_vm():
    d = made()
    p = d['pages']
    one = p[1]
    idle()
    one[5] = 'five'
    assert api('page_get', d, ('pages', 1, 5)) == 'five'
    one.extend('ab')
    assert api('page_get', d, ('pages', 1, 65)) == 'b'
    idle()
    p[0] = one
    p.append(one)
    idle()
    api('page_set', d, ('pages', 0, 5), 'x')
    assert one[5] == 'x' == api('page_get', d, ('pages', 40, 5)) == p[1][5]
    del p[1]
    idle()
    assert api('page_get', d, ('pages', 0, 65)) == 'b'
    p.clear()
    idle()
    one[0] = 'alone'
    assert one[0] == 'alone' and one[5] == 'x' and len(one) == 66
    m.keep(one)
    assert api('kept')[0][0] == 'alone'
    d['pages'] = [one, one]
    m.keep(d)
    idle()
    api('page_set', d, ('pages', 1, 1), 'twice')
    assert one[1] == 'twice'
    del d['pages'], one
    idle()
    m.take()

def handed_over():
    # The inner list goes out by itself, and C writes in it then.
    d = made()
    one = d['pages'][7]
    for turn in range(100):
        m.hold(one)
        m.poke(turn % 64, turn)
        assert one[turn % 64] == turn == api('page_get', d, ('pages', 7, turn % 64))
        if turn % 30 == 0:
            idle(70)
    m.start()
    idle()
    api('page_set', d, ('pages', 7, 3), 'end')
    assert one[3] == 'end'
    m.take()

def nested():
    inner = [[0] * 40 for _ in range(10)]
    d = api('dict_new', 'pages', [inner, [inner, inner]] + [[0] * 300])
    m.keep(d)
    api('lent', d, 'pages')
    idle()
    api('page_set', d, ('pages', 1, 1), [5])
    assert d['pages'][1] == [inner, [5]]
    d['pages'][0][3][2] = 9
    assert api('page_get', d, ('pages', 0, 3))[2] == 9
    d['pages'].append(d['pages'])
    idle()
    d['pages'].pop()
    idle()
    m.take()

import gc
for f in written_through_the_outer, kept_by_c, changed_by_the_vm, handed_over, nested:
    f()
    gc.collect()
    idle()
    f()
";

const LISTS_THAT_A_DICTIONARY_KEEPS: &str = "
api = m.api
def idle():
    # Enough calls for the bridge to let be the lists that C let go of.
    for _ in range(150):
        api('hash', 1)

def fill(l, n):
    for i in range(n):
        l.append(i)
def store(l, v):
    for i in range(len(l)):
        l[i] = v
def swap(l):
    for i in range(len(l) // 2):
        l[i], l[-1 - i] = l[-1 - i], l[i]
CHANGES = [
    lambda l: fill(l, 5), lambda l: store(l, 'x'), swap, lambda l: l.pop(), lambda l: l.sort(key=str),
    lambda l: l.insert(1, 2.5), lambda l: l.extend('ab'), lambda l: l.__setitem__(0, None),
    lambda l: l.__setitem__(slice(1, 2), [7, 8, 9]), lambda l: l.__delitem__(0), lambda l: l.reverse(),
    lambda l: l.__iadd__([3]), lambda l: l.__imul__(2), lambda l: l.remove(l[-1]), lambda l: l.clear(),
]
def changed():
    d = api('dict_new', 'l', ['a', 'b', 'c'], 'e', [], 'n', [[1], [2]])
    l, w = d['l'], ['a', 'b', 'c']
    # (What C borrows from a dictionary lasts while C has the dictionary, as
    # it has a module's.)
    m.keep(d)
    assert api('lent', None, 'l') == ('a', 'b', 'c')
    idle()
    for turn in range(3):
        for change in CHANGES:
            if len(w) < 3:
                l.extend('pqr')
                w.extend('pqr')
            change(l)
            change(w)
            # (Through the reference that C borrowed, and by asking again.)
            assert api('lent') == tuple(w) == tuple(l)
            assert api('lent', None, 'l') == tuple(w)
            if turn == 1:
                idle()
            elif turn == 2:
                api('dict_poke', d, 'l', turn)
                if w:
                    w[0] = turn
                assert l == w and api('lent') == tuple(w)
    idle()
    d['n'][0].append(5)
    d['e'].append(d['n'])
    assert api('lent', d, 'e') == ([[1, 5], [2]],) and api('lent', d, 'n') == ([1, 5], [2])
    m.take()

def replaced():
    # The list that a dictionary has is another one, or has another holder.
    l = [1, 2]
    d, other = api('dict_new', 'l', l), {}
    m.keep(d, other)
    idle()
    assert api('dict_set', other, 'k', l) == 0 and api('dict_set', other, 'j', l) == 0
    idle()
    l.append(3)
    assert api('lent', other, 'k') == api('lent', other, 'j') == api('lent', d, 'l') == (1, 2, 3)
    api('dict_set', d, 'l', [9])
    idle()
    l[0] = 0
    assert api('lent', d, 'l') == (9,) and api('lent', other, 'k') == (0, 2, 3)
    del other['k']
    other.pop('j')
    idle()
    # C has it once more, with nothing else to keep its struct.
    m.keep(l)
    l.append(4)
    assert api('kept') == [(0, 2, 3, 4)]
    m.keep(d)
    api('dict_set', d, 'l', l)
    idle()
    m.hold(l)
    m.poke(1, 'c')
    assert l == [0, 'c', 3, 4] == d['l'] == list(api('lent', d, 'l'))
    m.start()
    d.clear()
    idle()
    l.append(5)
    assert api('astuple', l) == (0, 'c', 3, 4, 5)
    m.take()

def many():
    ds = [api('dict_new', 'l', [i], 'm', [i] * (i % 9)) for i in range(300)]
    m.keep(*ds)
    idle()
    for i in range(0, 300, 7):
        ds[i]['l'].append(i)
        ds[i]['m'].append(i)
    for i, d in enumerate(ds):
        assert api('lent', d, 'l') == ((i, i) if i % 7 == 0 else (i,))
        assert len(api('lent', d, 'm')) == i % 9 + (i % 7 == 0)
    for i, d in enumerate(ds):
        assert api('dict_poke', d, 'l', -i) and d['l'][0] == -i
    del ds[::2]
    m.keep(*ds)
    idle()
    for d in ds:
        d['l'] += [1]
        assert api('lent', d, 'l') == tuple(d['l'])
    m.take()

def on_threads():
    import threading
    d = api('dict_new', 'l', [0])
    m.keep(d)
    idle()
    def run():
        for i in range(200):
            d['l'].append(i)
            api('hash', i)
    ts = [threading.Thread(target=run) for _ in range(3)]
    for t in ts: t.start()
    for t in ts: t.join()
    assert len(api('lent', d, 'l')) == 601 and api('lent', d, 'l') == tuple(d['l'])
    m.take()

for _ in range(12):
    changed()
    replaced()
many()
on_threads()
";

const CHECKS_AND_CONVERSIONS: &str = "
api = m.api
class WithGet:
    def __getitem__(self, i): return i
class Hidden:
    __getitem__ = None
class Text(str): pass
class Raw(bytes): pass
class Whole:
    def __index__(self): return 5
def checked(o):
    first = api('checks', o)
    assert first == api('checks', o)
    return first
# (A sequence, a mapping, a number, a buffer, an index, callable.)
for o in [[], [[1], 2], (), 'ab', range(3), WithGet(), Hidden(), Text('a')]:
    assert checked(o) == (1, 1, 0, 0, 0, 0), o
for o in [b'a', bytearray(b'a'), memoryview(b'a'), Raw(b'a')]:
    assert checked(o) == (1, 1, 0, 1, 0, 0), o
for o in [{}, {'a': 1}]:
    assert checked(o) == (0, 1, 0, 0, 0, 0), o
for o in [1, 1 << 80, True, Whole()]:
    assert checked(o) == (0, 0, 1, 0, 1, 0), o
for o in [set(), None, object()]:
    assert checked(o) == (0, 0, 0, 0, 0, 0), o
assert checked(1.5) == (0, 0, 1, 0, 0, 0)
assert checked(int) == (0, 0, 0, 0, 0, 1)
for o in [1.5, float('nan'), 2.0]:
    assert api('float', o) is o
for o in [7, 1 << 80]:
    assert api('number', o) == (o, float(o), 1, 0)
assert api('number', True) == (1, 1.0, 0, 0)
assert api('number', Text('12')) == (12, 12.0, 0, 0)
assert api('float', '1_000.5') == 1000.5 and api('float', Raw(b' 2.5 ')) == 2.5
for bad in ['1__0', '', 'i', b'x', Raw(b'q')]:
    try:
        api('float', bad)
    except ValueError as e:
        assert str(e) == 'could not convert string to float: ' + repr(bad), e
    else:
        raise AssertionError(bad)
class Meta(type): pass
A, B = Meta('A', (), {}), Meta('B', (), {})
class Same:
    def __hash__(self): return hash(m.Num)
    def __eq__(self, other): return other is m.Num
of = {int: 1, A: 'a', m.Num: 'num', m.Kind: 'kind'}
def look(k): return api('dict_get', of, k)
for _ in range(50):
    assert [look(k) for k in (int, A, B, str, m.Num, m.Row, m.Kind, Same())] == [
        1, 'a', 'nothing', 'nothing', 'num', 'nothing', 'kind', 'num']
    assert of[m.Num] == 'num' and m.Row not in of and of[Same()] == 'num'
";

const ERRORS_TEXTS_AND_BUFFERS: &str = r"
api = m.api
class Custom(Exception):
    made = 0
    def __init__(self, *args):
        Custom.made += 1
        super().__init__('custom', *args)
class Wants(Exception):
    def __init__(self, a, b): super().__init__(a, b)
def errors(n):
    for i in range(n):
        for kind in (ValueError, KeyError, RuntimeError, OSError, Custom, UnicodeError):
            try: api('dropped', kind, 'text', 3)
            except kind as e:
                assert type(e) is kind and e.args[-1] == 'text' and e.__context__ is None and e.__cause__ is None
                assert e.args == (('custom', 'text') if kind is Custom else ('text',))
                e.args = ('spoiled',)
                e.note = i
            else: assert False
            try: api('raise', kind)
            except kind as e: assert e.args == (('custom',) if kind is Custom else ()) and not hasattr(e, 'note')
            try: api('raise', kind, 'text')
            except kind as e: assert e.args[-1] == 'text' and not hasattr(e, 'note')
        assert raised(api, 'raise', Wants, 'x')[0] == 'TypeError' and raised(api, 'raise', 5, 'x')[0] == 'SystemError'
        kept = api('caught', lambda: api('raise', ValueError, 'one'))
        other = api('caught', lambda: api('raise', ValueError, 'one'))
        assert kept is not other and kept.args == other.args == ('one',)
        kept.args = (i,)
        assert api('caught', lambda: api('raise', ValueError, 'one')).args == ('one',)
        try:
            try: api('raise', KeyError, 'first')
            except KeyError: api('raise', ValueError, 'second')
        except ValueError as e: assert type(e.__context__) is KeyError and e.__context__.args == ('first',)
        assert api('caught', lambda: i) == i
errors(200)
def texts(n):
    alive = []
    for i in range(n):
        for s in ('', 'a', 'word %d' % i, '\u00e9t\u00e9 %d' % i, '\u4e2d\u6587' * (i % 5), '\U0001f600' + str(i), 'x' * (i % 300), 'a\0b'):
            data = s.encode()
            assert api('utf8', s) == data and api('text', data) == s and api('texts', data) == s.split('\0')[0]
            assert api('concat', s, s) == s + s and hash(api('text', data)) == hash(s) and {s: 1}[api('text', data)] == 1
            alive.append(api('text', data))
        for bad in (b'\xff', b'a\xc3', b'\xed\xa0\x80', b'ok\x80ok'):
            assert raised(api, 'text', bad)[0] == raised(api, 'texts', bad)[0] == 'UnicodeDecodeError'
        assert raised(api, 'utf8', '\ud800')[0] == 'UnicodeEncodeError' and raised(api, 'utf8', b'x')[0] == 'TypeError'
        alive = alive[-20:]
    assert alive[-1] == 'a\0b' and alive[-2] == 'x' * ((n - 1) % 300)
texts(400)
def sequences(n):
    for i in range(n):
        x = Noted()
        xs = [x, i, 'a', (i,)]
        t = api('astuple', xs)
        assert t == tuple(xs) == api('tuple', xs) and t[0] is x and api('list', xs) == xs and api('list', xs) is not xs
        assert api('tuple', t) is t and api('list', t) == xs and api('tuple', 'ab') == ('a', 'b')
        assert api('list', {i: 1}) == [i] and api('list', range(3)) == [0, 1, 2] == api('list', iter([0, 1, 2]))
        assert api('list', {'a': 1}.items()) == [('a', 1)] and api('tuple', (y for y in xs)) == t
        assert raised(api, 'list', i)[0] == raised(api, 'tuple', i)[0] == 'TypeError'
        got = api('list', xs)
        got.append(i)
        assert len(xs) == 4 and len(got) == 5
        dead = Noted.dead
        x = xs = t = got = None
        assert Noted.dead == dead + 1
        assert [api('get', (1, i), k) for k in (0, 1, -1)] == [1, i, i] and api('get', [i, 2], slice(1)) == [i]
        assert raised(api, 'get', [1], 4) == ('IndexError', 'list index out of range')
        assert raised(api, 'get', [1], 'x')[0] == 'TypeError'
sequences(300)
def iterates(n):
    for i in range(n):
        d = {k: k * i for k in (1, 'a', (2,), 2.5)}
        for x in (d, d.keys(), d.values(), d.items(), [i, 2], (i, 'b'), 'a\u00e9', b'ab', {3, i}, range(i, i + 3),
                  reversed([1, i]), (y + 1 for y in (i, 2)), map(str, (i, 3)), zip('ab', (i, 1)), enumerate('ab'), [], {}):
            it = isinstance(x, (type(reversed([])), map, zip, enumerate, type(y for y in ())))
            want = None if it else list(x)
            got = api('each', x)
            assert got == want if not it else len(got) == 2, x
        assert api('each', d, lambda k: (k, i)) == [(k, i) for k in d]
        assert raised(api, 'each', d, lambda k: d.setdefault('new %d' % len(d))) == (
            'RuntimeError', 'dictionary changed size during iteration')
        xs = [1, 2, 3]
        assert api('each', xs, lambda x: xs.pop() if x == 1 else x) == [3, 2]
        assert raised(api, 'each', [1, 0], lambda x: 1 // x)[0] == 'ZeroDivisionError' and raised(api, 'each', i)[0] == 'TypeError'
        s = {1, 2}
        assert raised(api, 'each', s, lambda x: s.add(x + 100)) == ('RuntimeError', 'Set changed size during iteration')
iterates(200)
import array
def buffers(n):
    keep = None
    for i in range(n):
        b = bytes([i % 256]) * (i % 9 + 1)
        assert api('buffer', b, 0) == (b, len(b), 1, 1, 1, None, None, None, b)
        assert api('buffer', b, 0x8) == (b, len(b), 1, 1, 1, None, len(b), None, b)
        assert api('buffer', b, 0x1c) == (b, len(b), 1, 1, 1, 'B', len(b), 1, b)
        assert raised(api, 'buffer', b, 1)[0] == 'BufferError' and api('buffer', b'', 0x1c)[:2] == (b'', 0)
        a = bytearray(range(12))
        assert api('buffer', a, 1)[:3] == (bytes(a), 12, 0) and raised(api, 'buffer', i, 0)[0] == 'TypeError'
        a.append(1); a.pop()
        for v in (a, a[:0], memoryview(a), memoryview(a)[::2], memoryview(a)[::-1], memoryview(a)[2:9:3],
                  memoryview(a).cast('B', (3, 4)), memoryview(bytes(a))[1:]):
            want = memoryview(v).tolist()
            assert api('view', v) == (sum(want, []) if want and type(want[0]) is list else want)
        assert api('view', memoryview(a)[::-2], 1) == [12, 10, 8, 6, 4, 2]
        assert a == bytes(x + x % 2 for x in range(12)), a
        keep = memoryview(a)[::3]
        assert api('view', keep) == [0, 4, 6, 10] and api('view', keep, 2) == [2, 6, 8, 12] and a[9] == 12
        keep.release()
        assert raised(api, 'view', keep) == ('ValueError', 'operation forbidden on released memoryview object')
        a.append(5)
        assert api('view', array.array('B', a)) == list(a)
        assert api('numbers', i) == (i, -i, i + 0.25) and api('numbers', 1 << 40) == (1 << 40, -(1 << 40), (1 << 40) + 0.25)
buffers(300)
def mixed(n):
    # Dictionaries, strings, and numbers that C is done with, taken up again.
    alive = []
    for i in range(n):
        d = api('dict_new', 'k%d' % i, i + 0.5, i, 'v%d' % i)
        assert api('dict_get', d, 'k%d' % i) == i + 0.5 and api('dict_get', d, i) == 'v%d' % i
        alive.append((i, d))
        if i % 3 == 0:
            j, old = alive.pop(0)
            assert old == {'k%d' % j: j + 0.5, j: 'v%d' % j} == api('dict_new', *(z for kv in old.items() for z in kv))
    for j, d in alive:
        assert api('dict_next', d) == [('k%d' % j, j + 0.5), (j, 'v%d' % j)]
mixed(3000)
";

/// Function objects of a type of the extension's own, as Cython makes them:
/// called on their object, bound, with keywords, through C, and replaced.
const NUMBERS_THAT_C_WORKS_OUT: &str = r"
import math, operator
class I(int): pass
class F(float): pass
class T(str): pass
api = m.api
nan = float('nan')
numbers = [0, 1, -1, 2, -2, 7, -7, 63, 64, 1024, 1025, -1000, 2**30 - 1, 2**30, 1 - 2**30, -2**30,
           2**31, 2**62, 2**63 - 1, -2**63, 2**64, 10**30, True, False, 0.0, -0.0, 0.5, -2.5, 1e308,
           1e-320, math.inf, -math.inf, nan, 2.0**53, I(5), F(2.5), 3+4j]
ops = {'+': operator.add, '-': operator.sub, '*': operator.mul, '/': operator.truediv,
       '//': operator.floordiv, '%': operator.mod, '&': operator.and_, '|': operator.or_,
       '^': operator.xor, '>>': operator.rshift}
def shown(x): return type(x).__name__, repr(x)
def answer(f, *args):
    try:
        return shown(f(*args))
    except Exception as e:
        return type(e).__name__
def in_c(op, a, b):
    try:
        once, twice = api('arith', op, a, b)
    except Exception as e:
        return type(e).__name__, None
    return shown(once), twice if twice is None else shown(twice)
for _ in range(2):
    for op, f in ops.items():
        for a in numbers:
            for b in numbers:
                once, twice = in_c(op, a, b)
                assert once == answer(f, a, b), (op, a, b, once)
                if twice is not None:
                    assert twice == answer(f, f(a, b), b), (op, a, b, twice)
    for a in numbers[:21]:
        for b in (0, 1, 31, 32, 33, 34, 62, 63, 64, 100, True, -1):
            once, _t = in_c('<<', a, b)
            assert once == answer(operator.lshift, a, b), (a, b, once)
tests = [operator.lt, operator.le, operator.eq, operator.ne, operator.gt, operator.ge]
texts = ['', 'a', 'b', 'ab', 'abc', 'Z', '\xe9', '\uffff', '\U00010000', 'a\0', T('a'), 'a' * 50]
for values in (numbers[:-1] + ['1', None], texts + [b'a', 1]):
    for a in values:
        for b in values:
            for op, f in enumerate(tests):
                want = answer(f, a, b)
                assert answer(api, 'compare', op, a, b) == want, (op, a, b)
                got = answer(api, 'compare_bool', op, a, b)
                if a is b and op in (2, 3):
                    assert got == ('int', '10'[op - 2])
                elif want == 'TypeError':
                    assert got == want
                else:
                    assert got == ('int', str(int(want[1] == 'True'))), (op, a, b, got)
for xs in ([1, 2, 3], (5000, 6000), range(10), range(5000, 6000), [1.5, 2.5], [2**62, 2**62, 2**62], [],
           [1, 2.5, 2**40], {1, 2, 9000}, {7: 1, 8: 2}, (i * i for i in range(100)), [Num(1.0), 2]):
    want = xs if not isinstance(xs, type((i for i in ()))) else [i * i for i in range(100)]
    assert repr(api('sum', xs)) == repr(sum(want))
assert raised(api, 'sum', [1, 'a'])[0] == 'TypeError' and raised(api, 'sum', 5)[0] == 'TypeError'
";

const MAPS_OVER_C_FUNCTIONS: &str = r"
import sys
Func = m.Func
class P:
    m = Func('m')
class Picky:
    def __init__(self, n, error): self.n, self.error = n, error
    def __bool__(self):
        self.n -= 1
        if self.n == -1: raise self.error
        return True
def over(f, xs):
    out = []
    for x in map(f, xs): out.append(x)
    return out
def names(f, xs):
    # The callee's result is dropped, and the loop has more than one local.
    k = 0
    for k, x in enumerate(xs): pass
    for x in map(f, xs): k += 1
    return k
f, o = Func('f'), P()
g = o.m
for _ in range(300):
    for xs in ([1, 2, 3], (4, 5.5), range(3), range(9000, 9003), [], 'ab', {1: 2}, iter([o, None])):
        ys = list(xs) if not hasattr(xs, '__next__') else [o, None]
        assert over(f, xs) == [('f', (x,), {}) for x in ys]
        if not hasattr(xs, '__next__'):
            assert over(g, xs) == [('m', (o, x), {}) for x in ys]
            assert over(m.truth, xs) == [m.truth(x) for x in ys]
            assert names(f, xs) == names(repr, xs)
# An error in C, at its line, with the items before it seen; and one that ends
# the loop as an iterator's own end does.
def until(error, n):
    seen, it = 0, map(m.truth, [Picky(n, error)] * 6)
    try:
        for x in it: seen += 1
    except Exception as e:
        tb = e.__traceback__
        return seen, type(e).__name__, tb.tb_lineno - tb.tb_frame.f_code.co_firstlineno, len(list(it))
    return seen, None, len(list(it))
for _ in range(300):
    assert until(ValueError('x'), 3) == (3, 'ValueError', 3, 2)
    assert until(StopIteration(), 2) == (2, None, 3)
    assert until(None, 6) == (6, None, 0)
# A function that steps the very map that calls it.
class Steps:
    def __bool__(self):
        self.got.append(next(self.it, 'end'))
        return True
def stepping():
    s = Steps()
    s.got, s.it = [], None
    s.it = it = map(m.truth, [s, 1, s, 2, 3])
    n = 0
    for x in it: n += 1
    return n, s.got
for _ in range(300):
    assert stepping() == (3, [1, 1]), stepping()
# The caller's frame, seen from code that C calls.
class Looks:
    def __bool__(self):
        self.seen = sys._getframe(1).f_code.co_name, sys._getframe(1).f_locals['tag']
        return True
def looked(v, tag):
    for x in map(m.truth, [v, v]): pass
    return v.seen
for i in range(300):
    assert looked(Looks(), i) == ('looked', i)
";

const FUNCTIONS_OF_THE_EXTENSIONS_OWN: &str = r#"
import sys, types
Func, Host = m.Func, m.Host

class P:
    m = Func('m')
    def __init__(self, v=0): self.v = v
class Q(P):
    pass
class S:
    __slots__ = ('v',)
    m = Func('s')
class Hooked:
    m = Func('h')
    def __getattr__(self, name): return name
class Named:
    m = Func('g')
    def __getattribute__(self, name):
        return len if name == 'm' else object.__getattribute__(self, name)
for name in ('m', 'k', 'gone'):
    m.host(name, Func(name))
class Sub(Host):
    def twice(self, x): return self.m(x), self.k(x, y=x)

def calls(o, name, n):
    # A method called on its object, with and without keywords.
    for i in range(n):
        assert o.m() == (name, (o,), {})
        assert o.m(i) == (name, (o, i), {})
        assert o.m(i, k=2) == (name, (o, i), {'k': 2})
        assert o.m(k=i, j='x') == (name, (o,), {'k': i, 'j': 'x'})
        assert o.m(1, 2, 3, 4, 5, 6, 7, 8, i, k=1) == (name, (o, 1, 2, 3, 4, 5, 6, 7, 8, i), {'k': 1})
        assert o.m(*(i, 2), **{'z': i}) == (name, (o, i, 2), {'z': i})
for o, name in ((P(), 'm'), (Q(), 'm'), (S(), 's'), (Hooked(), 'h'), (Host(), 'm'), (Sub(), 'm')):
    calls(o, name, 400)

def bound(o, name, n):
    # The method read as a value, and called later.
    kind = types.MethodType
    for i in range(n):
        f = o.m
        assert type(f) is kind and f.__self__ is o and f.__func__ is type(o).m
        assert f(i) == (name, (o, i), {}) and f(i, k=1) == (name, (o, i), {'k': 1}) and f() == (name, (o,), {})
        assert f == o.m and hash(f) == hash(o.m)
    f = o.m
    for i in range(n):
        assert f(i, k=i) == (name, (o, i), {'k': i})
    assert list(map(f, range(n))) == [(name, (o, i), {}) for i in range(n)]
for o, name in ((P(), 'm'), (Q(), 'm'), (S(), 's'), (Hooked(), 'h'), (Host(), 'm'), (Sub(), 'm')):
    bound(o, name, 300)

def through_the_class(n):
    f, o = P.m, P()
    for i in range(n):
        assert P.m is f and P.m(o, i) == ('m', (o, i), {}) and f(i, a=i) == ('m', (i,), {'a': i})
        assert Host.m('x', b=i) == ('m', ('x',), {'b': i})
        assert Q.m() == ('m', (), {})
through_the_class(400)

def shadowed(n):
    # An object's own attribute goes first.
    out = []
    for i in range(n):
        p = P(i)
        if i % 3 == 0:
            p.m = lambda *a, i=i, **k: ('own', i, a, k)
        out.append(p.m(i, k=1))
        out.append(p.m(i))
    for i in range(n):
        a, b = out[2 * i], out[2 * i + 1]
        if i % 3 == 0:
            assert a == ('own', i, (i,), {'k': 1}) and b == ('own', i, (i,), {})
        else:
            assert a[0] == b[0] == 'm' and a[1][1:] == b[1][1:] == (i,) and a[1][0].v == i
shadowed(600)

def hooks(n):
    o = Named()
    for i in range(n):
        assert o.m('abc') == 3
hooks(300)

def replaced(n):
    # The class's attribute changes under the loop.
    class C:
        m = Func('first')
    c, out = C(), []
    for i in range(n):
        out.append(c.m(i, k=i)[0] if i % 2 else c.m(i)[0])
        if i == n // 4:
            C.m = Func('second')
        elif i == n // 2:
            C.m = lambda self, x, k=None: ('third', x, k)
        elif i == 3 * n // 4:
            C.m = property(lambda self: lambda x, k=None: ('fourth', x))
        elif i == 7 * n // 8:
            C.m = Func('fifth')
    return [x for i, x in enumerate(out) if i == 0 or out[i - 1] != x]
for n in (80, 800, 4000):
    assert replaced(n) == ['first', 'second', 'third', 'fourth', 'fifth'], replaced(n)

def failing(o, n):
    said = 0
    for i in range(n):
        try:
            o.m(1, fail=i)
        except ValueError as e:
            said += e.args == (i,)
        try:
            o.named(fail=i)
        except ValueError as e:
            said += e.args == (i,)
        except AttributeError:
            said += 1
    return said
assert failing(P(), 300) == failing(Host(), 300) == failing(Sub(), 300) == 600

def usual(n):
    # Methods from a type's table, of the two conventions that take keywords.
    h, s = Host(), Sub()
    named, packed = h.named, s.packed
    for i in range(n):
        assert h.named(i, k=2) == (7, (i,), {'k': 2}) == named(i, k=2)
        assert s.named(1, 2, 3, 4, 5, 6, 7, i, k=2) == (7, (1, 2, 3, 4, 5, 6, 7, i), {'k': 2})
        assert h.packed(i, k=2, j=i) == ((i,), {'k': 2, 'j': i})
        assert packed(k=i) == ((), {'k': i}) and h.packed() == ((), None)
        assert Host.named(h, a=i) == (7, (), {'a': i})
        assert m.call(add, a=i, b=2) == i + 2
        assert s.twice(i) == (('m', (s, i), {}), ('k', (s, i), {'y': i}))
usual(400)
assert raised(lambda: Host.named(3, a=1)) == ('TypeError', "descriptor 'named' for '_values.Host' objects doesn't apply to a 'int' object")
assert raised(lambda: Host.named()) is not None

def from_c(n):
    # C calls the methods by name, and by what the class has.
    h, p, s, q = Host(), P(), Sub(), S()
    for i in range(n):
        for o, name in ((h, 'm'), (p, 'm'), (s, 'm'), (q, 's')):
            assert m.method(o, 'm', i) == (name, (o, i), {}) and m.method(o, 'm') == (name, (o,), {})
            f = m.special(o, 'm')
            assert f.__self__ is o and f(i) == (name, (o, i), {})
            assert m.with_dict(f, (i, 2)) == (name, (o, i, 2), {}) == m.with_dict(f, (i, 2), {})
            assert m.with_dict(f, (i,), {'k': i}) == (name, (o, i), {'k': i})
        assert m.special(h, 'missing') == 'nothing' and m.special(p, '__init__')(i) is None and p.v == i
        assert m.with_dict(add, (i, 1)) == i + 1 == m.with_dict(add, (i,), {'b': 1})
from_c(300)
assert m.method(Hooked(), 'm', 1)[0] == 'h' and raised(m.method, Host(), 'missing')[0] == 'AttributeError'

def looked_up_again():
    # What C finds in a class is what it holds now.
    class C:
        x = 1
        def f(self): return 'f'
    c = C()
    for i in range(50):
        assert m.special(c, 'x') == C.x and m.special(c, 'f')() == C.f(c)
        C.x = i
        assert m.special(c, 'x') == i
        if i == 20:
            C.f = lambda self: 'g'
        if i == 40:
            del C.x
            assert m.special(c, 'x') == 'nothing'
            C.x = 5
    class D(C): pass
    assert m.special(D(), 'x') == 49
    D.x = 'own'
    assert m.special(D(), 'x') == 'own' and m.special(c, 'x') == 49
    del D.x
    assert m.special(D(), 'x') == 49
looked_up_again()

def counted(n):
    # Nothing keeps the arguments, the objects, or the functions.
    arg, o, h = Noted(), P(), Host()
    before = [sys.getrefcount(x) for x in (arg, o, h, P.m, Host.m)]
    for i in range(n):
        o.m(arg), o.m(arg, k=arg), h.m(arg), h.m(k=arg), h.named(arg, k=arg), h.packed(arg, k=arg)
        f = o.m
        f(arg), f(arg, k=arg), m.method(h, 'm', arg), m.special(o, 'm')(arg), m.with_dict(f, (arg,))
        try:
            o.m(fail=arg)
        except ValueError:
            pass
    del f
    after = [sys.getrefcount(x) for x in (arg, o, h, P.m, Host.m)]
    # (The code that ran may keep the functions, each a few times.)
    assert before[:3] == after[:3] and max(after[3:]) < max(before[3:]) + 50, (before, after)
    was = Noted.dead
    for i in range(n):
        P().m(Noted()), P().m(k=Noted()), Sub().m(Noted()), Host().named(Noted(), k=Noted())
    assert Noted.dead == was + 5 * n
counted(500)

def named_reads(n):
    # getattr and hasattr of a C method, on the type's own objects and on a
    # subclass's, whose instances and class may have the name themselves.
    class Own(Host):
        def packed(self, *a, **k): return 'own', a
    h, s, o, r = Host(), Sub(), Own(), Row(3)
    for i in range(n):
        f = getattr(h, 'named', None)
        assert f(i, k=1) == (7, (i,), {'k': 1}) and f.__self__ is h
        assert getattr(s, 'named')(i) == (7, (i,), {}) and getattr(o, 'packed', None)(i) == ('own', (i,))
        assert hasattr(h, 'named') and hasattr(s, 'packed') and not hasattr(h, 'nothing')
        assert getattr(h, 'nothing', i) == i and getattr(h, 'm', None)(i) == ('m', (h, i), {})
        assert getattr(m.Bare(), 'three', None)() == 3
        q = Sub()
        if i % 2:
            q.named = i
        assert getattr(q, 'named', None) == (i if i % 2 else q.named)
    Own.named = len
    assert getattr(o, 'named', None)([1, 2]) == 2 and getattr(h, 'named')(1) == (7, (1,), {})
named_reads(400)

def natives(n):
    # C calls the VM's own functions and methods, found by name or bound.
    import threading
    lock, rlock, xs, d, seen = threading.Lock(), threading.RLock(), [], {}, []
    class L(list):
        def append(self, x):
            seen.append(x)
            list.append(self, x)
    own = L()
    for i in range(n):
        for k in (lock, rlock):
            leave = m.special(k, '__exit__')
            assert m.special(k, '__enter__')() is True and (k is rlock or k.locked())
            assert leave.__self__ is k
            assert m.with_dict(leave, (None, None, None)) is None
        assert not lock.locked()
        m.method(xs, 'append', i), m.call(xs.append, -i), m.method(d, 'setdefault', i), m.method(own, 'append', i)
        assert m.call(len, xs) == 2 * i + 2 and m.call(d.get, i, 3) is None and m.call(d.get, -1, 3) == 3
        assert m.call(max, 1, i, 2) == max(1, i, 2) and m.call(isinstance, i, int) is True
        assert m.call('-'.join, ['a', 'b']) == 'a-b' and m.call(sorted, [2, 1], reverse=False) == [1, 2]
        assert m.call(sum, [Num(1), Num(2)], Num(0)) == Num(3)
    assert xs == [x for i in range(n) for x in (i, -i)] and seen == own == list(range(n))
    assert raised(m.call, xs.append) is not None and raised(m.call, len, 3)[0] == 'TypeError'
    assert raised(m.call, lock.release)[0] == 'RuntimeError' and raised(m.call, [].pop) == ('IndexError', 'pop from empty list')
natives(400)

def parsed(n):
    parsed, plain, wrong = m.parsed, m.plain, []
    for i in range(n):
        assert parsed(i) == (i, None, 0.5, None) and parsed(i, 2, last=i) == (i, 2, 0.5, i)
        assert parsed(last=1, size=i, second=2, first=i) == (i, 2, float(i), 1)
        assert parsed(first=abs, second=-i) == (i, -i, 0.5, None)
        assert plain(i, b=2) == (i, 2) and plain(b=i, a=3) == (3, i) and plain(i) == (i, 0)
        try:
            plain(i, c=2)
        except TypeError as e:
            wrong.append(str(e))
    assert set(wrong) == {"this function got an unexpected keyword argument 'c'"} and len(wrong) == n
    for f, said in (
        (lambda: parsed(), "parsed() missing required argument 'first' (pos 1)"),
        (lambda: parsed(size=2), "parsed() missing required argument 'first' (pos 1)"),
        (lambda: parsed(1, first=2), "argument for parsed() given by name ('first') and position (1)"),
        (lambda: parsed(1, 2, second=2), "argument for parsed() given by name ('second') and position (2)"),
        (lambda: parsed(1, second=2, other=3), "parsed() got an unexpected keyword argument 'other'"),
        (lambda: parsed(1, other=3, second=2), "parsed() got an unexpected keyword argument 'other'"),
        (lambda: parsed(1, 2, 3, 4), "parsed() takes at most 3 positional arguments (4 given)"),
        (lambda: parsed(1, 2, 3, 4, 5), "parsed() takes at most 4 arguments (5 given)"),
        (lambda: plain(1, 2, 3), "function takes at most 2 arguments (3 given)"),
        (lambda: plain(a=1, b=2, c=3), "function takes at most 2 keyword arguments (3 given)"),
        (lambda: plain(b=3), "function missing required argument 'a' (pos 1)"),
        (lambda: plain(1, a=3), "argument for function given by name ('a') and position (1)"),
    ):
        assert raised(f) == ('TypeError', said), (raised(f), said)
parsed(400)

assert m.blocks() == 49

# What a function"s own module and self are, by which pickle finds it.
import pickle, sys, types
def named(f):
    return f.__name__, f.__qualname__, f.__module__
assert m.api.__self__ is m and named(m.api) == ("api", "api", "_values")
for protocol in range(pickle.HIGHEST_PROTOCOL + 1):
    assert pickle.loads(pickle.dumps(m.api, protocol)) is m.api
home = sys.modules["made_home"] = types.ModuleType("made_home")
for turn in range(40):
    f = m.api("new_function", home, "made_home")
    assert named(f) == ("made_self", "made_self", "made_home")
    assert f.__self__ is home and f() is home
    home.made_self = f
    assert pickle.loads(pickle.dumps(f)) is f
    f = m.api("new_function", ..., ...)
    assert f.__module__ is None and f.__self__ is None and f() == "NULL"
    who = [turn]
    f = m.api("new_function", who, home)
    assert f.__module__ is home and f.__self__ is who and f() is who
del sys.modules["made_home"]
"#;

const CYCLES_THROUGH_C: &str = r"
import gc, weakref
Branch, branches = m.Branch, m.branches
gc.collect()
start = branches()[0]
alive = lambda: branches()[0] - start

def collected(n):
    gc.collect()
    assert alive() == n, (alive(), n)

# Trees that nothing refers to any more: that only C has seen, and that
# Python code has.
def tree(look):
    b = Branch()
    b.grow(3)
    for kid in b.kids if look else ():
        kid.grow(2)
        assert len(kid.kids) == 2 and kid.parent is b
        kid.other = kid.kids
    return b
for look in 0, 1:
    b = tree(look)
    n = alive()
    assert n == (10 if look else 4), n
    collected(n)
    kid = b.kids[0]
    del b
    collected(n)
    assert len(kid.parent.kids) == 3 and kid.parent.kids[0] is kid
    del kid
    collected(0)

# What C keeps lives, with all that it refers to.
b = tree(1)
b.kids[1].kids[0].keep()
del b
collected(10)
b = branches()[1].parent.parent
assert [len(k.kids) for k in b.kids] == [2, 2, 2]
Branch().keep()
collected(11)
del b
collected(1)

# Through a tuple of C's, and what Python has made.
b = Branch(); b.pack(b); collected(2)
del b; collected(1)
b = Branch(); b.pack([b]); b.other[1].append(b.other); collected(2)
kept = b.other
del b; collected(2)
assert kept[0].other is kept and kept[1][0] is kept[0]
del kept; collected(1)
b = Branch(); b.other = {'b': b, 'f': lambda: b}; collected(2)
del b; collected(1)

# Through a dictionary that C reads.
b = Branch(); b.table(b); collected(2)
del b; collected(1)
b = Branch(); b.grow(1); b.table(b.kids[0]); t = b.other
del b; collected(3)
assert len(t) == 2 and t[t['x']].kids == [t['x']]
del t; collected(1)

# Through what else Python has made.
import functools
class Own: pass
def own(b): o = Own(); o.b = b; return o
for make in (lambda b: iter([b]), lambda b: map(b.add, [b]), lambda b: (b for _ in [1]),
             lambda b: {b}, lambda b: {b: 1}.keys(), lambda b: lambda: b, own,
             lambda b: functools.partial(b.add, 1), lambda b: b.add, lambda b: ValueError(b),
             lambda b: functools.partial(print, x=[b]), lambda b: enumerate([b])):
    b = Branch(); b.other = make(b); collected(2)
    x = b.other
    del b; collected(2)
    del x; collected(1)

# A class that Python makes over it, and its instances' attributes.
class Twig(Branch):
    def __init__(self): self.it = self
class Leaf(Branch):
    __slots__ = 'it', '__weakref__'
for make in Twig, Leaf:
    b = make(); b.it = b; b.grow(2); b.pack([b.kids, b])
    seen = []
    if make is Leaf: r = weakref.ref(b, seen.append)
    collected(4)
    assert b.it is b and len(b.kids) == 2 and type(b.kids[1]) is make
    del b
    collected(1)
    assert make is Twig or r() is None and seen == [r]

# Garbage goes by itself, and what isn't garbage stays.
b = Branch()
for i in range(300):
    b.add(Branch())
    x = Branch(); x.grow(20); x.other = [x]
    tuple([] for _ in range(20))
del x
assert alive() < 4000, alive()
assert len(b.kids) == 300 and all(k.parent is b for k in b.kids)
collected(302)
del b
collected(1)
";

const CLASSES_THAT_C_GENERATES: &str = r#"
import sys
from typing import Generic, TypeVar, Union, get_args

T = TypeVar('T')

def made(give_up=False):
    return m.make_class('Made', (Generic[T],), (Generic,), give_up)

class L(list): pass

for i in range(60):
    for make in list, L:
        kept = [make(range(n)) for n in (1, 2, 9, 40, 200)]
        kept.append(make([Noted(), 'x', [1], 2.5]))
        for l in kept:
            want = list(l)
            while want:
                assert m.pop_last(l) is want.pop()
                assert len(l) == len(want) and l == want
                if len(want) % 7 == 3:
                    want.append(i); l.append(i); want.pop(); l.pop()
            assert raised(m.pop_last, l) == ('IndexError', 'pop from empty list')
            l.extend(range(20))
            assert m.pop_last(l) == 19 and l == list(range(19))
            del l[3:]
            assert m.pop_last(l) == 2 and l == [0, 1]
assert Noted.dead > 110
Noted.dead = 0

for i in range(40):
    d = {'a': Noted(), 'b': 2}
    keys, values, items = (m.dict_view(d, k) for k in range(3))
    assert [type(v) for v in (keys, values, items)] == [
        type(d.keys()), type(d.values()), type(d.items())]
    d['c'] = 3
    assert list(keys) == ['a', 'b', 'c'] and list(values)[1:] == [2, 3]
    assert ('c', 3) in items and len(items) == 3 and keys == d.keys() | set()
    assert sorted(m.dict_view({3: 4, 1: 2}, 2)) == [(1, 2), (3, 4)]
    dead = Noted.dead
    del d, items, values
    assert Noted.dead == dead
    del keys
    assert Noted.dead == dead + 1

def resized():
    for items in [], [1], [Noted(), 'x', 2.5], list(range(30)):
        for size in 0, 1, 2, 3, 10, 40:
            got = m.resized(items, size)
            assert type(got) is tuple and len(got) == size
            assert got[:len(items)] == tuple(items)[:size]
            assert all(x is items for x in got[len(items):])

class Steps:
    def __init__(self, n): self.n = n
    def __iter__(self): return self
    def __next__(self):
        if self.n == 0: raise StopIteration('end')
        self.n -= 1
        return self.n

class Sends(Steps):
    def send(self, value): return 'sent', value

def sends():
    def gen():
        got = yield 1
        got = yield got
        return got
    g = gen()
    assert m.send(g, None) == (1, 1) and m.send(g, 'x') == (1, 'x')
    assert m.send(g, 'y') == (0, 'y') and m.send(g, None) == (0, None)
    for it in [iter([1]), iter((1,)), iter({1: 2}), iter({1}), iter(range(1, 2)), zip([1]),
               map(abs, [-1]), filter(None, [1]), iter({2: 1}.values()), reversed([1])]:
        first = (1,) if type(it) is zip else 1
        assert m.send(it, None) == (1, first) and m.send(it, None) == (0, None), it
        kind = type(it).__name__
        assert raised(m.send, it, 3) == (
            'AttributeError', "'%s' object has no attribute 'send'" % kind)
    s = Steps(1)
    assert m.send(s, None) == (1, 0) and m.send(s, None) == (0, 'end')
    assert m.send(Sends(1), None) == (1, 0) and m.send(Sends(1), 2) == (1, ('sent', 2))
    assert raised(m.send, map(int, ['x']), None)[0] == 'ValueError'
    assert raised(m.send, [], None) == ('AttributeError', "'list' object has no attribute 'send'")

class Plain: pass
class Sub(Plain): pass

def follow(X, x, y):
    slot = m.slot
    seen = []
    def init(self, a, b=2): seen.append((a, b))
    for o in x, y:
        assert slot('neg', o) is None is slot('len', o) is slot('add', o, 1)
    X.__init__ = init
    assert slot('init', x, (1,), None) == 0 and seen.pop() == (1, 2)
    assert slot('init', x, (), dict(b=3, a=4)) == 0 and seen.pop() == (4, 3)
    assert raised(slot, 'init', x, (), None)[0] == 'TypeError'
    X.__init__ = lambda self: 5
    assert raised(slot, 'init', x, (), None) == (
        'TypeError', "__init__() should return None, not 'int'")
    del X.__init__
    X.__repr__ = lambda self: 'r'
    X.__len__ = lambda self: 7
    X.__hash__ = lambda self: 8
    X.__eq__ = lambda self, other: other == 1 or NotImplemented
    X.__add__ = lambda self, other: ('add', other)
    X.__radd__ = lambda self, other: ('radd', other)
    X.__neg__ = lambda self: 'neg'
    X.__getitem__ = lambda self, k: ('item', k)
    X.__iter__ = lambda self: iter('ab')
    X.__call__ = lambda self, *a, **k: (a, k)
    stored = []
    X.__setitem__ = lambda self, k, v: stored.append((k, v))
    for o in x, y:
        assert slot('repr', o) == 'r' and slot('len', o) == 7 and slot('hash', o) == 8
        assert slot('eq', o, 1) is True and slot('eq', o, 2) is NotImplemented
        assert slot('add', o, 3) == ('add', 3) and slot('neg', o) == 'neg'
        assert slot('item', o, 4) == ('item', 4) and list(slot('iter', o)) == ['a', 'b']
        assert slot('call', o, (1,), dict(b=2)) == ((1,), {'b': 2})
        assert slot('store', o, 1, 2) == 0 and stored.pop() == (1, 2)
        assert raised(slot, 'store', o, 1) == ('AttributeError', '__delitem__')
    type(y).__neg__ = lambda self: 'own'
    X.__neg__ = lambda self: 'new'
    assert slot('neg', x) == 'new' and slot('neg', y) == 'own'
    del type(y).__neg__
    assert slot('neg', y) == 'new'
    for name in ('__neg__', '__len__', '__add__', '__radd__', '__getitem__',
                 '__setitem__', '__iter__', '__eq__', '__hash__', '__repr__', '__call__'):
        delattr(X, name)
    for o in x, y:
        for name in 'neg', 'len', 'iter':
            assert slot(name, o) is None
        assert slot('add', o, 1) is None is slot('item', o, 1) is slot('store', o, 1, 1)
        assert slot('hash', o) == hash(o) and slot('repr', o) == repr(o) != 'r'

for i in range(40):
    follow(Plain, Plain(), Sub())
    sends()
    resized()
    X = made()
    assert X.__orig_bases__ == (Generic[T],), X.__orig_bases__
    assert X.__mro__ == (X, Generic, object), X.__mro__
    assert X.__name__ == X.__qualname__ == X.__module__ == 'Made'
    assert not hasattr(X, 'gone')
    assert type(X) is type and isinstance(X(), Generic)
    assert get_args(Union[X, int]) == (X, int)
    x = X()
    assert x() == X.__call__(x) == 'slot' and x.__init__() is None
    assert X.__str__(x) == X.other(x) == x.other() == 'method'

    class Y(X):
        def __init__(self): self.a = 5
    assert Y().a == 5 and Y.__orig_bases__ == (Generic[T],)
    # What's stored on the class, or taken from it, C finds in the slots of
    # the class and its subclasses.
    follow(X, X(), Y())
    # One that C gives up before it's ready frees what it holds.
    before = sys.getrefcount(T)
    for j in range(20):
        assert made(True) is None
    assert sys.getrefcount(T) - before < 5

# A package whose __init__ is compiled comes before its source, and a source
# before an extension that a later directory has.
import importlib.machinery, os, shutil, tempfile

def write(name, text=None):
    path = os.path.join(place, *name.split('/'))
    os.makedirs(os.path.dirname(path), exist_ok=True)
    if text is None:
        shutil.copy(m.__file__, path)
    else:
        with open(path, 'w') as f: f.write(text)
    return path

place = os.path.realpath(tempfile.mkdtemp())
suffix = importlib.machinery.EXTENSION_SUFFIXES[0]
held, path = sys.modules.pop('_values'), list(sys.path)
try:
    init = write('one/_values/__init__' + suffix)
    write('one/_values/__init__.py', 'raise AssertionError')
    write('one/_values/part.py', 'from . import slot; name = __name__')
    write('one/plain.py', 'name = "source"')
    write('two/plain' + suffix)
    sys.path[:0] = [os.path.join(place, 'one'), os.path.join(place, 'two')]
    importlib.invalidate_caches()
    import _values, plain
    assert _values is not m and _values.__file__ == init, _values.__file__
    assert _values.__path__ == [os.path.dirname(init)] and _values.__package__ == '_values'
    assert type(_values.__spec__.loader).__name__ == 'ExtensionFileLoader'
    from _values.part import name, slot
    assert name == '_values.part' and slot('repr', 5) == '5' and plain.name == 'source'
finally:
    sys.modules.update(_values=held)
    sys.path[:] = path
    if os.name != 'nt':
        shutil.rmtree(place)
"#;

/// What C finds by a name after it was found before: methods, attributes,
/// and none, of objects and classes that change in between.
const NAMES_THAT_CHANGE_BETWEEN_CALLS: &str = r#"
import gc, weakref
get = lambda o, name: m.api("getattr", o, name)
put = lambda o, name, v: m.api("setattr", o, name, v)
have = lambda o, name: [type(x) if type(x) is type else x for x in m.probe(o, name)]

class Base:
    def run(self, x=None): return "base", x
class A(Base):
    limit = 5
    def __init__(self): self.v = 0
    def step(self, by=1):
        self.v += by
        return self.v
    def swap(self, x=None):
        # It replaces itself while it runs.
        A.swap = lambda self, x=None: ("new", x)
        gc.collect()
        return "old", x
class Slotted:
    __slots__ = ("v", "w")
    def step(self): return self.v
class Hooked:
    def __getattr__(self, name):
        if name.startswith("no"): raise AttributeError(name)
        return name
class Sees:
    def __getattribute__(self, name): return lambda *a: (name, a)
class Shut:
    def __setattr__(self, name, v): object.__setattr__(self, name, (v, v))
class Prop:
    @property
    def p(self): return self.q
    @p.setter
    def p(self, v): self.q = v + 1

def methods(n):
    a = A()
    for i in range(n):
        assert m.method(a, "step") == i + 1
        assert m.method(a, "run") == ("base", None) and m.method(a, "run", i) == ("base", i)
    # The object's own goes first, and the class's is back after that.
    a.run = lambda *x: ("own", x)
    assert m.method(a, "run") == ("own", ()) and m.method(a, "run", 3) == ("own", (3,))
    assert m.method(A(), "run") == ("base", None)
    del a.run
    assert m.method(a, "run", 3) == ("base", 3)
    # A nearer class's, then none at all.
    A.run = lambda self, x=None: ("nearer", x)
    assert m.method(a, "run", 1) == ("nearer", 1)
    del A.run
    assert m.method(a, "run", 1) == ("base", 1)
    old, Base.run = Base.run, lambda self, x=None: ("changed", x)
    assert m.method(a, "run", 1) == ("changed", 1)
    del Base.run
    assert raised(m.method, a, "run") == ("AttributeError", "'A' object has no attribute 'run'")
    Base.run = old
    assert m.method(a, "run", 1) == ("base", 1)
    # What is no method: called without the object.
    Base.run = staticmethod(lambda *x: ("static", x))
    assert m.method(a, "run", 1) == ("static", (1,))
    Base.run = classmethod(lambda *x: x)
    assert m.method(a, "run", 1) == (A, 1)
    Base.run = old
    assert m.method(a, "swap", 1) == ("old", 1) and m.method(a, "swap", 1) == ("new", 1)
    assert raised(m.method, a, "step", "x")[0] == "TypeError"
    assert m.method(Sees(), "step", 1) == ("step", (1,))
    assert raised(m.method, Hooked(), "step") == ("TypeError", "'str' object is not callable")
    # Another class for the object.
    class B(Base):
        def step(self): return "B"
    a.__class__ = B
    assert m.method(a, "step") == "B"
    # Nothing here keeps a function.
    f = weakref.ref(B.step)
    B.step = None
    assert f() is None
methods(1)
for i in range(300):
    a = A()
    a.v = i
    assert m.method(a, "step") == i + 1

def attributes(n):
    a, s, h = A(), Slotted(), Hooked()
    s.v = 1
    for i in range(n):
        assert have(a, "none") == have(s, "w") == have(s, "none") == [0, 0, 0, 0]
        assert raised(get, a, "none") == ("AttributeError", "'A' object has no attribute 'none'")
        assert get(a, "v") == 0 and get(a, "limit") == 5 and get(s, "v") == 1
        assert get(h, "x") == "x" and raised(get, h, "nox") == ("AttributeError", "nox")
        assert have(h, "nox") == [0, 0, 0, 0]
    a.none = 7
    assert get(a, "none") == 7 and get(A(), "limit") == 5 and have(A(), "none") == [0, 0, 0, 0]
    assert have(a, "none")[:2] == [1, 1]
    del a.none
    A.none = 8
    assert get(a, "none") == 8
    A.none = property(lambda self: 1 / 0)
    assert raised(get, a, "none")[0] == "ZeroDivisionError"
    del A.none
    assert have(a, "none") == [0, 0, 0, 0]
    A.__getattr__ = lambda self, name: name * 2
    assert get(a, "none") == "nonenone" and get(a, "v") == 0
    del A.__getattr__
    assert raised(get, a, "none")[0] == "AttributeError"
    s.w = 9
    assert get(s, "w") == 9
    a.__dict__["none"] = 3
    assert get(a, "none") == 3
    a.__dict__ = {"other": 4}
    assert get(a, "other") == 4 and have(a, "v") == [0, 0, 0, 0]
attributes(3)
attributes(200)

def stores(n):
    a, s, p, shut = A(), Slotted(), Prop(), Shut()
    for i in range(n):
        for name in ("v", "w"):
            put(a, name, i)
            put(s, name, i)
        assert a.__dict__ == {"v": i, "w": i} and s.v == s.w == i
        put(p, "p", i)
        assert p.__dict__ == {"q": i + 1} and p.p == i + 1
        put(shut, "v", i)
        assert shut.v == (i, i)
        assert raised(put, s, "other", 1)[0] == "AttributeError"
        assert raised(put, 5, "other", 1)[0] == "AttributeError"
        # What was there goes at once.
        put(a, "v", Noted())
        dead = Noted.dead
        put(a, "v", i)
        assert Noted.dead == dead + 1
    seen = []
    A.v = property(lambda self: "class's", lambda self, v: seen.append(v))
    put(a, "v", 5)
    assert seen == [5] and a.v == "class's"
    del A.v
    put(a, "v", 6)
    assert a.v == 6
    A.__setattr__ = lambda self, name, v: seen.append((name, v))
    put(a, "v", 7)
    assert seen == [5, ("v", 7)] and a.v == 6
    del A.__setattr__
    put(a, "v", 8)
    assert a.v == 8
stores(3)
stores(200)
"#;

const FORMATS_NUMBERS_AND_METACLASSES: &str = r#"
import array, sys, warnings

class Ix:
    def __init__(self, v): self.v = v
    def __index__(self): return self.v

def units(n):
    c = m.convert
    big, arr = 2 ** 64 + 5, array.array('b', [1, 2])
    def says(unit, *args): return raised(c, unit, *args)
    int_error = "'%s' object cannot be interpreted as an integer"
    for i in range(n):
        # Those with a range, and those that wrap.
        for unit, least, most in (('b', 0, 255), ('h', -2 ** 15, 2 ** 15 - 1), ('i', -2 ** 31, 2 ** 31 - 1)):
            assert c(unit, least) == least and c(unit, Ix(most)) == most
            kind = {'b': 'unsigned byte', 'h': 'signed short', 'i': 'signed'}[unit]
            assert says(unit, least - 1) == ('OverflowError', kind + ' integer is less than minimum')
            assert says(unit, most + 1) == ('OverflowError', kind + ' integer is greater than maximum')
            assert says(unit, 1.5) == ('TypeError', int_error % 'float')
        for unit, bits in (('B', 8), ('H', 16), ('I', 32), ('K', 64)):
            assert c(unit, -1) == 2 ** bits - 1 and c(unit, big) == 5 and c(unit, Ix(big)) == 5
        assert says('K', 1.5) == ('TypeError', 'argument 1 must be int, not float')
        assert c('L', -2 ** 63) == -2 ** 63 and says('L', 2 ** 63) == ('OverflowError', 'int too big to convert')
        assert c('n', 9) == 9 and says('n', 2 ** 63) == ('OverflowError', 'Python int too large to convert to C ssize_t')
        assert c('d', 3) == 3.0 and c('D', 3) == 3 + 0j and c('D', 1 + 2j) == 1 + 2j
        assert says('d', 'x') == says('D', 'x') == ('TypeError', 'must be real number, not str')
        assert c('p', []) == 0 and c('p', 'x') == 1
        # One character.
        assert c('c', b'q') == b'q' == c('c', bytearray(b'q')) and c('C', '\u20ac') == '\u20ac'
        assert says('c', 'q') == ('TypeError', 'argument 1 must be a byte string of length 1, not str')
        assert says('c', b'qq')[1] == 'argument 1 must be a byte string of length 1, not a bytes object of length 2'
        assert says('C', 'qq')[1] == 'argument 1 must be a unicode character, not a string of length 2'
        # Text and bytes.
        assert c('s', 'text') == 'text' and c('z', None) is None and c('y', b'ab') == b'ab'
        assert says('s:name', b'x') == ('TypeError', 'name() argument 1 must be str, not bytes')
        assert says('z', 5)[1] == 'argument 1 must be str or None, not int' and says('s;own words', 5) == ('TypeError', 'own words')
        assert says('s', 'a\0b') == ('ValueError', 'embedded null character')
        assert says('y', b'a\0b') == ('ValueError', 'embedded null byte')
        for unit in 's#', 'y#':
            assert c(unit, b'a\0b') == b'a\0b'
            assert says(unit, 5) == ('TypeError', "a bytes-like object is required, not 'int'")
            assert says(unit, bytearray(b'x'))[1] == 'argument 1 must be read-only bytes-like object, not bytearray'
            assert says(unit, arr)[0] == 'TypeError'
        assert c('s#', '\xe9') == b'\xc3\xa9' and says('y', 'x') == ('TypeError', "a bytes-like object is required, not 'str'")
        assert c('y*', b'ab') == (b'ab', 1) and c('y*', arr) == (b'\1\2', 0) and c('s*', 'ab') == (b'ab', 1)
        assert c('w*', bytearray(b'ab')) == (b'ab', 0)
        assert says('w*', b'ab')[1] == 'argument 1 must be read-write bytes-like object, not bytes'
        assert says('y*', memoryview(b'abcd')[::2])[0] == 'BufferError'
        assert c('es', '\xe9') == b'\xe9' and says('es', 'a\0')[1] == 'argument 1 must be encoded string without null bytes, not str'
        assert says('es', b'x')[1] == 'argument 1 must be str, not bytes' and c('et', b'x') == b'x'
        assert says('et', 5)[1] == 'argument 1 must be str, bytes or bytearray, not int'
        # Objects.
        d = {}
        assert c('O!', d) is d and says('O!', [])[1] == 'argument 1 must be dict, not list'
        assert c('O&', d) is d and says('O&', None) == ('SystemError', 'argument 1 (unspecified)')
        assert says('U', 5)[1] == 'argument 1 must be str, not int' and says('S', 'x')[1] == 'argument 1 must be bytes, not str'
        assert says('Y', b'x')[1] == 'argument 1 must be bytearray, not bytes' and c('O', d) is d
        # How many.
        assert c('|s') == 'none' and says('s:f') == ('TypeError', 'f() takes exactly 1 argument (0 given)')
        assert says('|s:f', 1, 2)[1] == 'f() takes at most 1 argument (2 given)' and says('s')[1] == 'function takes exactly 1 argument (0 given)'
        # Items within items.
        assert c('(i(si))', (1, ('a', 3))) == (1, ('a', 3))
        assert says('(i(si)):g', (1, ('a', 'b'))) == ('TypeError', "'str' object cannot be interpreted as an integer")
        assert says('(i(si)):g', (1, (2, 3)))[1] == 'g() argument 1, item 1, item 0 must be str, not int'
        assert says('(i(si)):g', 5)[1] == 'g() argument 1 must be 2-item tuple, not int'
        assert says('(i(si)):g', (1,))[1] == 'g() argument 1 must be tuple of length 2, not 1'
    with warnings.catch_warnings(record=True) as seen:
        warnings.simplefilter('always')
        assert c('(i(si))', [1, ('a', 3)]) == (1, ('a', 3))
    assert [str(w.message) for w in seen] == ['argument must be 2-item tuple, not list']
units(60)

def cleaned_up(n):
    a = Noted()
    before = sys.getrefcount(a)
    for i in range(n):
        for args, e in (
            ((a, b'x', 'y', a, 'z'), TypeError), ((a, b'x', 'y', None, 3), SystemError), ((a, 5, 'y', a, 3), TypeError),
            ((a, b'x', 5, a, 3), TypeError), ((None, b'x', 'y', a, 3), SystemError),
        ):
            assert m.cleaned(*args) == (e, (0, 1, 1, 1))
    del args
    assert sys.getrefcount(a) == before
cleaned_up(60)

def names_and_old_ways(n):
    f, p = m.by_name, m.parse
    for i in range(n):
        assert f(1, 2) == f(1, b=2) == (1, 2, '-', -1) and f(1, 2, 's', d=4) == (1, 2, 's', 4)
        assert raised(f) == ('TypeError', 'by_name() takes at least 1 positional argument (0 given)')
        assert raised(f, 1) == ('TypeError', "by_name() missing required argument 'b' (pos 2)")
        assert raised(f, 1, 2, 's', 4) == ('TypeError', 'by_name() takes at most 3 positional arguments (4 given)')
        assert raised(f, 1, 2, 5) == ('TypeError', 'by_name() argument 3 must be str, not int')
        assert raised(lambda: f(1, 2, b=5)) == ('TypeError', "argument for by_name() given by name ('b') and position (2)")
        assert raised(lambda: f(1, 2, z=5)) == ('TypeError', "by_name() got an unexpected keyword argument 'z'")
        assert p('room', 'abcd') == (b'abcd', 1)
        assert raised(p, 'room', 'abcde') == ('ValueError', 'encoded string too long (5, maximum length 4)')
        assert p('i', 5) == 5 and raised(p, 'i', (5,)) == ('TypeError', "'tuple' object cannot be interpreted as an integer")
        assert p('(', (1, 2)) == (1, 2) and raised(p, '(', 5) == ('TypeError', 'argument must be 2-item tuple, not int')
        assert raised(p, '2', (1, 2)) == ('SystemError', 'old style getargs format uses new features')
        assert p('few', (1,)) == (1, 1) and p('few', (1, 2)) == (1, 2)
        assert raised(p, 'few', ()) == ('TypeError', 'few expected at least 1 argument, got 0')
        assert raised(p, 'few', (1, 2, 3)) == ('TypeError', 'few expected at most 2 arguments, got 3')
        assert m.built() == [None, None, None, (1, 2), {'k': True}, 'hey!', 'u', ()]
names_and_old_ways(60)

def numbers_of_c(n):
    f = m.number
    for i in range(n):
        for which, name, small in ((0, 'C long', 0), (4, 'C ssize_t', 0)):
            assert f(which, -5) == -5 and raised(f, which, 2 ** 70) == ('OverflowError', 'Python int too large to convert to ' + name)
        assert f(0, Ix(3)) == f(1, Ix(3)) == f(6, Ix(3)) == f(7, Ix(3)) == f(9, Ix(3)) == 3 == f(5, 3)
        assert raised(f, 0, 1.5) == ('TypeError', "'float' object cannot be interpreted as an integer")
        for which in 2, 3, 4, 5:
            assert raised(f, which, 1.5) == raised(f, which, Ix(3)) == ('TypeError', 'an integer is required')
        assert raised(f, 2, -1) == ('OverflowError', "can't convert negative value to unsigned int")
        assert raised(f, 3, -1) == ('OverflowError', "can't convert negative int to unsigned")
        assert raised(f, 5, -1) == ('OverflowError', "can't convert negative value to size_t")
        assert raised(f, 3, 2 ** 64) == ('OverflowError', 'int too big to convert') and f(3, 2 ** 64 - 1) == -1
        assert f(6, 2 ** 64 + 7) == 7 and f(6, -2 ** 64 - 7) == -7
        assert f(7, 2 ** 70) == 2 ** 63 - 1 and f(7, -2 ** 70) == -2 ** 63
        assert raised(f, 8, 2 ** 70) == ('IndexError', "cannot fit 'int' into an index-sized integer")
        assert raised(f, 9, 2 ** 31) == ('OverflowError', 'Python int too large to convert to C int')
numbers_of_c(60)

def classes_of_c():
    # A metaclass of C's makes the class, with bases and data of its own.
    Tagged, Message = m.Tagged, m.Message
    ran = []
    class Python:
        pass
    class A(metaclass=Tagged):
        TAG = 'a'
    assert type(A) is Tagged and A.__bases__ == (Message,) and A.c_tag == 'a' == A.TAG
    assert A().mark() == 77 and isinstance(A(), Message)
    assert raised(lambda: Tagged('B', (), {})) == ('TypeError', 'no TAG in B')
    class Sub(Tagged):
        def __init__(cls, *args): ran.append(args[0])
    class C(metaclass=Sub):
        TAG = 'c'
    # (What C makes is a `Tagged`, so `Sub.__init__` has no part in it.)
    assert type(C) is Tagged and C.c_tag == 'c' and ran == []
    keep = [Tagged('K%d' % i, (Python,), {'TAG': i}) for i in range(300)]
    assert [k.c_tag for k in keep] == list(range(300)) and all(k().mark() == 77 for k in keep)
    assert Tagged.__basicsize__ > type.__basicsize__ > object.__basicsize__ and Message.__basicsize__ == 24
classes_of_c()

def places_in_a_dictionary():
    # While C has a dictionary, what is in it stays where it is, and nothing
    # else is there.
    class Own: pass
    for make in dict, list, set, Own, lambda: (Own(),), lambda: Own().__init__:
        for i in range(50):
            d = {k: make() for k in 'abcde'}
            places = m.places(d, tuple(d) * 2)
            assert len(set(places)) == 5 and places[:5] == places[5:]
places_in_a_dictionary()

def attributes_by_slots(n):
    # A type's own slots read and store the attributes of its objects.
    dead = []
    class Dies:
        def __init__(self, tag): self.tag = tag
        def __del__(self): dead.append(self.tag)
    class Sub(m.PairOwn):
        def __setattr__(self, name, value):
            super().__setattr__(name, (value,))
    class Fall(m.PairOwn):
        def __getattr__(self, name): return name * 2
    def store(p, v):
        p.x = v
        p.y = p.x
        return p.y
    def fail(p, name):
        try:
            if name == 'read': p.nothing
            elif name == 'store': p.nothing = 1
            else: p.call = fails
        except (AttributeError, KeyError) as e:
            return type(e).__name__, str(e)
    def fails(p): raise KeyError('no')
    def swap(p):
        p.x = 'swapped'
    for make in m.Pair, m.PairOwn, Fall:
        for i in range(n):
            p = make()
            v = [i]
            assert store(p, v) is v and p.x is v and store(p, i * 0.5) == i * 0.5 and store(p, 's%d' % i) == 's%d' % i
            p.x = Dies(i)
            assert p.x.tag == i and dead == []
            make_y = p.y = Dies(-i)
            del make_y
            p.y = None
            assert dead == [-i]
            p.call = swap
            assert dead == [-i, i] and p.x == 'swapped' and p.y is None
            dead.clear()
            assert fail(p, 'call') == ('KeyError', "'no'")
            if make is not Fall:
                assert fail(p, 'read') == ('AttributeError', "'_values.%s' object has no attribute 'nothing'" % make.__name__)
            else:
                assert p.nothing == 'nothingnothing'
            for q in (p, make()):
                for k in range(4):
                    q.x = q.y = k
                assert (q.x, q.y) == (3, 3)
            del p.x
            assert raised(getattr, p, 'x')[0] == 'AttributeError' if make is not Fall else p.x == 'xx'
        s = Sub()
        s.x = 1
        assert s.x == (1,)
attributes_by_slots(60)

def classes_stay():
    # The class of an object that C made.
    for i in range(60):
        n = m.Num(i)
        assert raised(setattr, n, '__class__', 1) == ('TypeError', "__class__ must be set to a class, not 'int' object")
        assert raised(setattr, n, '__class__', m.Row) == ('TypeError', '__class__ assignment only supported for mutable types or ModuleType subclasses')
        assert raised(delattr, n, '__class__')[0] == 'TypeError' and type(n) is m.Num is n.__class__
classes_stay()

def no_room():
    # An object without a `__dict__` has no attribute but its type's.
    class Sub(m.PairOwn): pass
    class Slim(m.PairOwn): __slots__ = ('z',)
    class Text(Sub): __slots__ = ()
    for i in range(60):
        for T in m.Pair, m.PairOwn:
            p, of = T(), "'_values.%s' object" % T.__name__
            assert raised(setattr, p, 'other', 1) == raised(delattr, p, 'other') == ('AttributeError', of + " has no attribute 'other'")
            assert raised(setattr, p, '__init__', 1) == raised(delattr, p, '__init__') == ('AttributeError', of + " attribute '__init__' is read-only")
            assert raised(lambda: p.__dict__) == ('AttributeError', of + " has no attribute '__dict__'") and not hasattr(p, '__dict__')
        for p, name in (m.Num(1), 'item'), (m.Row(3), '__len__'), (m.Kind(m.Num), '__init__'):
            of = "'_values.%s' object" % type(p).__name__
            for f, args in (setattr, (p, 'other', 1)), (delattr, (p, 'other')):
                assert raised(f, *args) == ('AttributeError', of + " has no attribute 'other' and no __dict__ for setting new attributes")
            assert raised(setattr, p, name, 1) == ('AttributeError', of + " attribute '%s' is read-only" % name)
        s = Sub()
        s.other = s.more = i
        assert s.other == i and s.__dict__ == {'other': i, 'more': i}
        s.x = 5
        assert s.x == 5 and 'x' not in s.__dict__
        del s.other
        assert not hasattr(s, 'other') and s.__dict__ == {'more': i}
        z = Slim()
        z.z, z.x = i, 2
        assert (z.z, z.x) == (i, 2) and not hasattr(z, '__dict__')
        assert raised(setattr, z, 'other', 1)[0] == 'AttributeError'
        t = Text()
        t.other = i
        assert t.other == i and t.__dict__ == {'other': i}
no_room()

def ends():
    # An object of a type that a spec made lets go of what it holds.
    import gc, weakref
    class K: pass
    def held(make):
        k = K()
        r = weakref.ref(k)
        o = make(k)
        del k
        gc.collect() if first else None
        assert r() is not None
        del o
        if r() is not None: gc.collect()
        return r() is None
    class Sub(m.Holder): pass
    class SubCloser(m.Closer): pass
    m.gone()
    calls = []
    for i in range(60):
        first = i < 2
        for T in m.Holder, m.Closer, m.Ender, Sub, SubCloser:
            assert held(T), T
            assert m.gone() == (T is not m.Ender), T
        for T in m.Closer, m.Ender, SubCloser:
            o = T(lambda: calls.append(i))
            assert calls == []
            del o
            if not calls: gc.collect()
            assert calls == [i], T
            calls.clear()
        assert m.gone() == 2 and m.risen() is None
        for T in m.Closer, m.Ender:
            o = T(lambda: calls.append(i) is None)
            del o
            assert calls == [i] and m.gone() == 0
            o = m.risen()
            assert type(o) is T
            del o
            assert calls == [i] and m.gone() == (T is m.Closer) and m.risen() is None
            calls.clear()
        l = [m.Holder(m.Holder(m.Holder())) for _ in range(3)]
        assert m.gone() == 0
        l.clear()
        assert m.gone() == 9
ends()

def slots_by_number():
    # Each slot of a spec is the one that its number says.
    for i in range(60):
        a = b = m.Closer()
        assert a @ 1 == ('@', '_values.Closer', 'int') and 1 @ a == ('@', 'int', '_values.Closer')
        a @= [i]
        assert a is b
        for x in m.Holder(), m.Ender():
            assert raised(lambda: x @ 1)[0] == raised(lambda: 1 @ x)[0] == 'TypeError'
            assert not m.vectored(x) and raised(x) == ('TypeError', "'%s' object is not callable" % ('_values.' + type(x).__name__))
        assert m.vectored(m.Holder)
slots_by_number()

def as_keys():
    # Extension objects as keys, compared by their type's slots or as themselves.
    for i in range(100, 160):
        for make in m.Num, lambda i: m.Closer(), lambda i: m.Pair():
            a, b, other = make(i), make(i), make(i + 1)
            same = a == b
            assert same == (make is m.Num) and (a != b) == (not same) and a == a and not a != a
            assert (a == other, a != other, a == None, a != 'x', a == 5000, 1.5 == a) == (False, True, False, True, False, False)
            d = {a: 'a', other: 'o'}
            assert d[a] == 'a' and d[other] == 'o' and (b in d) == same == (b in {a}) and d.get(b) == ('a' if same else None)
            d[b] = 'b'
            assert len(d) == 3 - same and d[b] == 'b' and d.setdefault(b, 0) == 'b' and d.pop(b) == 'b'
            assert raised(lambda: d[b])[0] == 'KeyError' and [b].count(a) == same and (a in [other, b]) == same
as_keys()

def bytes_read():
    class B(bytes): pass
    for i in range(300):
        for x in b'', b'a', b'some text', bytes([i % 255 + 1]) * i, B(b'sub'), ('%d' % i).encode():
            assert m.api('bytes', x, True) == x == m.api('bytes', x, None) and m.api('bsize', x) == len(x) and m.api('bchars', x) == x
        assert m.api('bytes', b'a\0b', True) == b'a\0b' and m.api('bchars', b'a\0b') == b'a'
        assert raised(lambda: m.api('bytes', b'a\0b', None)) == ('ValueError', 'embedded null byte')
        for bad in 'text', 5, None, bytearray(b'x'), m.Num(5):
            for call in ('bytes', bad, True), ('bytes', bad, None), ('bsize', bad), ('bchars', bad):
                assert raised(lambda: m.api(*call)) == ('TypeError', 'expected bytes, %s found' % ('_values.Num' if type(bad) is m.Num else type(bad).__name__)), call
bytes_read()

def groups():
    # A list for a group is warned of only where a unit gives out what the item owns.
    warned = {}
    for f, items in (('(ii)', [1, 2]), ('(nn)', [1, 2]), ('(dd)', [1.5, 2]), ('(lk)', [1, 2]), ('(pc)', [1, b'x']), ('(C)', ['x']), ('(D)', [1j]),
                     ('(s*)', ['a']), ('(y*i)', [b'a', 1]), ('(O&)', [5]), ('(i(ii))', [1, (2, 3)]), ('(bB)', [1, 2]),
                     ('(s)', ['a']), ('(is)', [1, 'a']), ('(z)', [None]), ('(y)', [b'a']), ('(y#)', [b'a']), ('(O)', [5]), ('(S)', [b'a']), ('(U)', ['a']),
                     ('(Y)', [bytearray(b'a')]), ('(i(iO))', [1, (2, 3)]), ('((ii)s)', [(1, 2), 'a'])):
        for args in items, tuple(items), items:
            with warnings.catch_warnings(record=True) as seen:
                warnings.simplefilter('always')
                assert m.grouped(f, args) is True, f
            assert not (seen and type(args) is tuple), f
        warned[f] = [str(w.message) for w in seen]
    borrowed = ['(s)', '(is)', '(z)', '(y)', '(y#)', '(O)', '(S)', '(U)', '(Y)', '(i(iO))', '((ii)s)']
    assert [f for f in warned if warned[f]] == borrowed, warned
    assert warned['(is)'] == ['argument must be 2-item tuple, not list']
    with warnings.catch_warnings():
        warnings.simplefilter('error')
        assert m.grouped('(ii)', [1, 2]) and m.grouped('(ii)', range(2)) and raised(lambda: m.grouped('(O)', [1]))[0] == 'DeprecationWarning'
groups()
"#;

const OBJECTS_THAT_C_USES_AGAIN: &str = "
import operator, os, weakref

def look(o, n):
    with o as same:
        assert same is o
        assert n in o and n + 1 not in o and 'x' not in o
    assert operator.contains(o, n)
    assert callable(o) and o(1, 2) == (n, (1, 2))
    assert list(reversed(o)) == [n, 2, 1]
    assert os.fspath(o) == f'spare/{n}'
    o.n = 7
    assert o.n == 7 and 7 in o
    return [o]

for turn in range(400):
    for alone in (False, True):
        a, found = m.spare(alone, turn)
        assert found == 1, found
        b, found = m.spare(alone, turn + 1)
        assert found == 1, found
        kept = look(a, turn) + look(b, turn + 1)
        assert kept[0] is a and kept[1] is b and a is not b
        if not alone:
            r = weakref.ref(a)
            assert r() is a
            del a, kept
            assert r() is None
            assert 7 in b
";

/// A slot that C defined is called as it stands, unless Python code has
/// replaced or overridden the method that it makes.
const SLOTS_COPIED_FROM_BUILTINS: &str = "
op = m.op
for x in (1.5, -2.0, float('inf'), -float('inf'), 0.0):
    # (A new one each time: what one is asked must not answer for others.)
    assert op('hash', m.real(x)) == hash(x)
    assert op('str', m.real(x)) == str(x) and op('repr', m.real(x)) == repr(x)
    assert op('true', m.real(x)) == bool(x)
    r = m.real(x)
    assert (hash(r), str(r), repr(r), bool(r), float(r)) == (hash(x), str(x), repr(x), bool(x), x)
    assert r == x and op('hash', r) == hash(x) and {x: 'at'}[r] == 'at'
    assert m.api('dict_get', {x: 'at'}, m.real(x)) == 'at'
    assert m.api('dict_get', {(x, 1): 'at'}, (m.real(x), 1)) == 'at'
    assert r + 1 == x + 1 and 2 * r == 2 * x and -r == -x and type(-r) is float
class Mine(m.Real):
    pass
for _ in range(300):
    assert op('hash', Mine(2.5)) == hash(2.5) and op('str', Mine(2.5)) == '2.5'
class Odd(m.Real):
    def __hash__(self):
        return 7
    def __bool__(self):
        return False
    def __repr__(self):
        return 'Odd'
assert (op('hash', Odd(2.5)), op('true', Odd(2.5)), op('repr', Odd(2.5))) == (7, 0, 'Odd')

w = m.RowCopy([1, 2, 3])
assert (op('len', w), op('get', w, 1), op('in', w, 3), op('true', w)) == (3, 2, 1, 1)
assert list(op('iter', w)) == [1, 2, 3] and op('repr', w) == '[1, 2, 3]'
op('set', w, 0, 'x')
assert w[0] == 'x' and len(w) == 3 and w == ['x', 2, 3] and list(w) == ['x', 2, 3]
assert op('len', m.RowCopy()) == 0 == op('true', m.RowCopy())
class Rows(m.RowCopy):
    def __len__(self):
        return 9
    def __getitem__(self, i):
        return ['mine', i]
assert op('len', Rows()) == 9 and op('get', Rows(), 4) == ['mine', 4]
";

const NUMBERS_THAT_C_WRITES: &str = "
import copy, json, math, struct
for _ in range(300):
    r = m.real(2.5)
    assert float.__repr__(r) == '2.5' and float.__add__(r, 1.0) == 3.5 and float.__eq__(r, 2.5)
for x in (2.0, 2.5, -0.0, float('inf'), 1e300):
    assert m.real(x).is_integer() == x.is_integer() and m.real(x).hex() == x.hex()
    assert json.dumps([m.real(x), {m.real(x): 1}]) == json.dumps([x, {x: 1}])
    assert '%s %r %g %.2f' % ((m.real(x),) * 4) == '%s %r %g %.2f' % ((x,) * 4)
    assert f'{m.real(x)} {m.real(x):.3f}' == f'{x} {x:.3f}' and struct.pack('d', m.real(x)) == struct.pack('d', x)
    assert math.copysign(1, m.real(x)) == math.copysign(1, x) and float(m.real(x)) == x
    assert abs(m.real(x)) == abs(x) and m.real(x) > -1.0 and sorted([m.real(x), -1.0])[1] == x
    assert sum([m.real(x), 1.0]) == x + 1.0 and max(m.real(x), -5.0) == x and hash((m.real(x),)) == hash((x,))
assert m.real(2.5).as_integer_ratio() == (5, 2) and int(m.real(2.5)) == 2 and round(m.real(2.5)) == 2
class Mine(m.Real):
    def __repr__(self):
        return 'Mine'
    def __add__(self, other):
        return 'sum'
for _ in range(300):
    a = Mine(1.5)
    assert repr(a) == 'Mine' and a + 1 == 'sum' and a - 1 == 0.5 and float.__repr__(a) == '1.5'
    a.at = 3
    assert a.at == 3 and a == 1.5 and hash(a) == hash(1.5)
class Sub(complex):
    pass
class By:
    def __init__(self, v):
        self.v = v
    def __complex__(self):
        return self.v
class Real:
    def __float__(self):
        return 1.5
for v, z in (2 + 3j, 2 + 3j), (4, 4), (True, 1), (2.5, 2.5), (10 ** 30, 1e30), (By(1 - 2j), 1 - 2j), (Real(), 1.5), (Sub(5j), 5j):
    assert m.parts(v) == (z.real, z.imag, True), v
for v, e in (10 ** 400, 'int too large to convert to float'), ('1', 'must be real number, not str'), (By(1.0), '__complex__ returned non-complex (type float)'):
    try:
        m.parts(v)
    except (TypeError, OverflowError) as got:
        assert str(got) == e and (type(got) is OverflowError) == (type(v) is int), got
    else:
        raise AssertionError(v)
names = 'long', 'index', 'float', 'negative', 'positive', 'invert', 'absolute'
class Turned(m.Dial):
    def __int__(self):
        return 1
    def __neg__(self):
        return 'back'
class Same(m.Dial):
    pass
def answers(x):
    out = []
    for name in names:
        try:
            out.append(m.api(name, x, None))
        except (TypeError, ValueError) as e:
            out.append(f'{type(e).__name__}: {e}')
    return out
for _ in range(100):
    for v in 5, -5, 0:
        plain = [v, v + 100, v / 2, -v, v + 1, ~v, abs(v)]
        assert answers(m.Dial(v)) == plain == answers(Same(v)), answers(m.Dial(v))
        assert (int(m.Dial(v)), float(m.Dial(v)), -m.Dial(v), +m.Dial(v), ~m.Dial(v), abs(m.Dial(v))) == (v, v / 2, *plain[3:])
        assert answers(Turned(v)) == [1, v + 100, v / 2, 'back', *plain[4:]]
    assert answers(m.Dial(13)) == ['ValueError: unlucky'] * 7 == answers(Same(13))
    assert answers(m.Dial(14))[3:] == ['14'] * 4
    assert answers(m.Dial(14))[:3] == [f'TypeError: {t}' for t in (
        '__int__ returned non-int (type str)', '__index__ returned non-int (type str)',
        '_values.Dial.__float__ returned non-float (type str)')], answers(m.Dial(14))
Same.__index__ = lambda self: 7
Same.__pos__ = lambda self: 'plus'
assert answers(Same(5)) == [5, 7, 2.5, -5, 'plus', ~5, 5]
del Same.__index__, Same.__pos__
assert answers(Same(5)) == [5, 105, 2.5, -5, 6, ~5, 5]
class Text(str, m.Lend):
    pass
class Both(m.Lend, str):
    pass
for t in m.Lend(), Text('abc'), Both('abc'):
    try:
        memoryview(t)
    except TypeError as e:
        assert str(e) == repr(t) + ' lends no format'
    else:
        raise AssertionError(t)
    assert b'x' + t == b'xlent' and b'-'.join([t, t]) == b'lent-lent' and bytes(t.__buffer__(0)) == b'lent'
    assert b'lent.'.startswith(t)
kinds = {b.__name__: type('Mixed', (m.Lend, b), {}) for b in (int, float, complex, str, bytes, tuple, list, dict, set, ValueError)}
for _ in range(300):
    assert kinds['int'](3) + 1 == 4 and repr(kinds['int'](3)) == '3' == str(kinds['int']('3')) and kinds['int']() == 0
    assert kinds['float'](2.5) * 2 == 5.0 and kinds['complex'](1, 2).imag == 2.0 and hash(kinds['str']('at')) == hash('at')
    assert kinds['str']('abc').upper() == 'ABC' and f'{kinds[\"str\"](7)!r:>4}' == \" '7'\" and kinds['bytes'](b'ab')[1] == 98
    assert kinds['tuple']('ab') == ('a', 'b') and kinds['list']('ab') == ['a', 'b'] and kinds['dict'](a=1) == {'a': 1}
    assert kinds['set']('aa') == {'a'} and kinds['ValueError']('x', 1).args == ('x', 1)
class Next(int):
    def __new__(cls, x):
        return int.__new__(cls, x + 1)
class Far(kinds['int']):
    pass
class NextFar(m.Lend, Next):
    pass
class Own(m.Lend, int):
    def __new__(cls, x):
        return super().__new__(cls, x)
assert Far(3) + 1 == 4 and type(Far(3)) is Far and int.__new__(Far, 3) == 3
for make, cls, by in (m.Lend.__new__, Far, 'Far'), (NextFar, NextFar, 'int'), (Own, Own, 'int'):
    for args in (3,), ():
        if make is not Own or args:
            try:
                make(cls, 3) if make is m.Lend.__new__ else make(3)
            except TypeError as e:
                assert str(e) == f'_values.Lend.__new__({cls.__name__}) is not safe, use {by}.__new__()', e
            else:
                raise AssertionError(cls)
class First(bytes, m.Lend):
    pass
class Later(m.Lend, bytes):
    pass
assert bytes(memoryview(First(b'own'))) == b'own' and memoryview(First(b'own')).format == 'B'
assert b'x' + First(b'own') == b'xown' and bytes(Later(b'own').__buffer__(0)) == b'lent'
rows = [m.real(float(i)) for i in range(500)]
assert rows == [float(i) for i in range(500)] and len(set(rows)) == 500
del rows
assert [float(m.real(i / 2)) for i in range(500)] == [i / 2 for i in range(500)]
z = m.real(1 + 2j)
assert type(z).__name__ == 'Turn' and repr(z) == 'Turn(1)' and complex.__repr__(z) == '(1+2j)'
assert (hash(z), z.__hash__(), complex.__hash__(z)) == (hash(1 + 2j),) * 3 and {1 + 2j: 'at'}[z] == 'at'
assert z.conjugate() == 1 - 2j and complex(z) == z == 1 + 2j and z + 1 == 2 + 2j and abs(m.real(3 + 4j)) == 5.0
assert (z.real, z.imag) == (1.0, 2.0) and z.imag.is_integer()
for _ in range(300):
    r, z = m.loose(2.5), m.loose(1 + 2j)
    assert float.__repr__(r) == '2.5' and float.__add__(r, 1.0) == 3.5 and float.__eq__(r, 2.5)
    assert float.__neg__(r) == -2.5 and float.__lt__(r, 3.0) and float.__format__(r, '.1f') == '2.5'
    assert complex.conjugate(z) == 1 - 2j and complex.__repr__(z) == '(1+2j)' and hash(z) == hash(1 + 2j)
    assert float.real.__get__(r) == 2.5 and complex.imag.__get__(z) == 2.0
    assert float.__float__(r) == 2.5 and float.__int__(r) == 2
    assert float.__radd__(r, 1.0) == 3.5 == float.__add__(1.0, r) and float.__pow__(r, 2) == 6.25
    assert float.__divmod__(r, 1.0) == (2.0, 0.5) and float.__bool__(r) and float.__abs__(r) == 2.5
    assert float.__getnewargs__(r) == (2.5,) and float.__add__(r, 'x') is NotImplemented
    assert (repr(r), str(r), repr(z), str(z)) == ('2.5', '2.5', 'Turn(1)', 'Turn(1)')
    assert z + 1 == 2 + 2j == 1 + z and z == 1 + 2j == z and z != 1 and not m.loose(0.0) and not m.loose(0j)
    assert r > 2 and 2 < r and r >= r and not r < 2 and -r == -2.5 and r ** 2 == 6.25 and 1 // r == 0.0
for x in (2.0, 2.5, -0.0, float('inf'), 1e300):
    r = m.loose(x)
    assert isinstance(r, float) and type(r) is not float and r.is_integer() == x.is_integer()
    assert json.dumps([r, {r: 1}]) == json.dumps([x, {x: 1}]) and json.dumps(r, indent=1) == json.dumps(x)
    assert f'{r} {r:.3f} %r %g' % (r, r) == f'{x} {x:.3f} %r %g' % (x, x)
    assert r + 1 == x + 1 and r == x and hash(r) == hash(x) and struct.pack('d', r) == struct.pack('d', x)
try:
    m.loose(2.5) + 'x'
except TypeError as e:
    assert str(e) == \"unsupported operand type(s) for +: '_values.Loose' and 'str'\", e
try:
    json.dumps(z)
except TypeError as e:
    assert str(e) == 'Object of type LooseTurn is not JSON serializable'
";

const SLOTS_THAT_C_ASKS_FOR: &str = "
op = m.op
def fails(what, f, *args):
    try:
        f(*args)
    except what as e:
        return str(e)
    raise AssertionError((what, args))

class Same(m.Full):
    pass
class Other(m.Full):
    def __getitem__(self, key):
        return ['mine', key]
    def __setitem__(self, key, v):
        self.kept = key, v
    def __contains__(self, x):
        return x == 'x'
    def __len__(self):
        return 77
    def __bool__(self):
        return False
    def __hash__(self):
        return 5
    def __repr__(self):
        return 'Other'
    def __iter__(self):
        return iter('ab')
    def __add__(self, other):
        return 'added', other
    def __radd__(self, other):
        return 'radded', other
class Told(Same):
    def __str__(self):
        return 'told'

def of_c(o, n):
    assert op('get', o, 'k') == ('get', n, 'k') == o['k']
    assert 'none' in fails(KeyError, op, 'get', o, None)
    assert op('in', o, n) == 1 and op('in', o, n + 1) == 0 and op('in', o, 'x') == 0
    assert n in o and n + 1 not in o
    assert op('len', o) == n == len(o)
    assert op('true', o) == (n != 3) == bool(o)
    assert op('hash', o) == n + 1000 == hash(o)
    assert op('repr', o) == f'Full({n})' == repr(o)
    assert list(op('iter', o)) == [n, 5] == list(o)
    assert op('add', o, 1) == ('left', 1) == o + 1
    assert op('add', 1, o) == ('right', 1) == 1 + o
    assert 'unsupported operand' in fails(TypeError, op, 'add', o, [])
    assert 'can only concatenate list' in fails(TypeError, op, 'add', [], o)

for turn in range(300):
    for cls in (m.Full, Same):
        o = cls(turn % 7)
        of_c(o, turn % 7)
        assert op('str', o) == f'full {turn % 7}' == str(o)
        assert op('set', o, 'k', 4) == 0
        of_c(o, 4)
        assert 'int' in fails(TypeError, op, 'set', o, 'k', 'no')
        assert op('set', o, 'k', -2) == 0
        assert fails(ValueError, op, 'len', o) == 'less than nothing'
    o = Told(2)
    of_c(o, 2)
    assert op('str', o) == 'told' == str(o)
    o = Other(1)
    assert op('get', o, 'k') == ['mine', 'k'] and op('in', o, 'x') == 1 and op('in', o, 1) == 0
    assert op('set', o, 1, 2) == 0 and o.kept == (1, 2)
    assert (op('len', o), op('true', o), op('hash', o)) == (77, 0, 5)
    assert op('repr', o) == 'Other' and op('str', o) == 'full 1' and list(op('iter', o)) == ['a', 'b']
    assert op('add', o, 1) == ('added', 1) and op('add', 1, o) == ('radded', 1)
    # The subclass's reflected method goes first.
    assert op('add', m.Full(1), o)[0] == 'radded'
    if turn == 200:
        # What Python stores on a class is what C finds from then on.
        Same.__contains__ = lambda self, x: x == 'stored'
        Same.__len__ = lambda self: 12
        Same.__add__ = lambda self, x: 'stored'
        o = Same(3)
        assert op('in', o, 'stored') == 1 and op('in', o, 3) == 0
        assert op('len', o) == 12 and op('add', o, 1) == 'stored'
        o = Told(3)
        assert op('in', o, 'stored') == 1 and op('len', o) == 12
        del Same.__contains__, Same.__len__, Same.__add__

# An object has a dictionary only if its type asks for one.
a, b = m.spare(False, 1)[0], m.spare(True, 1)[0]
for o in (a, b, m.Full(1)):
    assert not hasattr(o, '__dict__')
    assert 'no attribute' in fails(AttributeError, setattr, o, 'other', 1)
Same(1).other = 1

for n in (0, 1, -1, -2, 2**31 - 1, -2**31, 100000, -100000):
    assert op('long', n) == (n, -7), n
";

/// What C lets go of dies then, or at the latest when C next calls Python,
/// and not only when the call into C that is under way ends.
const WHAT_C_LETS_GO_OF: &str = r#"
import weakref
import _values as m
q = m.seq
class P:
    def __init__(self, k): self.k = k
class S:
    __slots__ = ("k", "__weakref__")
    def __init__(self, k): self.k = k
class D(P):
    def __del__(self): log.append(self.k)
class L(list): pass
class N:
    def __init__(self, k): self.held = [D(k), P(k)]
def started(k):
    def g():
        try:
            yield k
        finally:
            log.append(k)
    it = g()
    next(it)
    return it
def check(make, kind, logs):
    refs, alive, done = [], [], []
    log.clear()
    def f(k):
        alive.append(sum(r() is not None for r in refs))
        done.append(log == list(range(k)))
        o = make(k)
        refs.append(weakref.ref(o))
        return o
    q("over", f, 40, kind)
    assert alive == [0] * 40, (make, kind, alive)
    assert not any(r() for r in refs)
    assert log == (list(range(40)) if logs else [])
    assert all(done) or not logs, (make, kind, done)
log = []
for make, logs in (P, 0), (S, 0), (D, 1), (lambda k: L([k]), 0), (N, 1), (started, 1):
    for kind in range(5):
        # (A list subclass has no hash.)
        if kind != 3 or make(1).__hash__:
            check(make, kind, logs)
log.clear()
try:
    q("over_raised", lambda: D(7))
except KeyError as e:
    assert e.args == ("mine",) and e.__context__ is None
else:
    raise AssertionError("no KeyError")
assert log == [7]
# A finalizer that raises, and one that calls C again.
class R:
    def __init__(self, k): self.k = k
    def __del__(self):
        log.append(q("over", D, 1, 0))
        log.append(self.k)
log.clear()
q("over", R, 3, 1)
assert log == [0, None, 0, 0, None, 1, 0, None, 2], log
"#;

/// Lists of lists that C makes, and goes on writing in by macros while Python
/// code has them, and lists that contain themselves.
const LISTS_OF_LISTS_THAT_C_WRITES: &str = r#"
import _values as m
q = m.seq
def cell(k, r, c): return k * 1000 + r * 100 + c
def rows(n, w, deep, writes, looks):
    kept, seen, k = [], [], 0
    def inner(row): return row[0] if deep else row
    def f(rows):
        nonlocal k
        if kept: assert kept[0] is rows and kept[1] is rows[0]
        else: kept[:] = [rows, rows[0]]
        if looks:
            assert [inner(r)[:w] for r in rows[:n]] == [[cell(k, r, c) for c in range(w)] for r in range(n)]
        if writes == 1: inner(rows[0])[0] = "p"
        if writes == 2: inner(rows[-1]).append(k)
        if writes == 3: rows.append([[k] * w] if deep else [k] * w)
        if writes == 4: rows.reverse(); rows.reverse(); inner(rows[n // 2]).sort(reverse=True)
        if looks: seen.append(tuple(tuple(inner(r)) for r in rows))
        k += 1
    got, views = q("rows", f, n, w, *([1] if deep else []))
    assert got is kept[0] and len(views) == 6
    if looks: assert views == seen
    last = [[cell(5, r, c) for c in range(w)] for r in range(n)]
    if not writes: assert [inner(r) for r in got] == last
for n, w in (1, 1), (3, 4), (5, 9), (70, 2), (3, 80), (100, 70):
    for deep in False, True:
        for writes in range(5):
            for looks in True, False:
                rows(n, w, deep, writes, looks)
def rings(n):
    found = []
    def f(one): found.append(one)
    ring = q("rings", f, n)
    assert len(ring) == n and all(r[0] is ring and r[1] == i for i, r in enumerate(ring))
    assert all(a is b for a, b in zip(ring, found))
    ring[0][1] = "x"
    assert ring[-1][0][0][1] == "x"
    ring.clear()
for n in 1, 2, 7, 40, 400: rings(n)
# One that a call is given over and over, and that Python or C writes in at times.
def passes(n):
    l = [[i] for i in range(n)]
    lens = []
    q("over", lambda k: (l.append([k]) if k % 7 == 0 else None, lens.append(len(l)), l)[2], 50, 1)
    assert lens == [n + k // 7 + 1 for k in range(50)] and l[-1] == [49]
for n in 0, 3, 63, 64, 65, 1000: passes(n)
# One that C appends to, and that either side writes in or reads meanwhile.
def grows(n, more):
    l = m.start()
    l.extend(range(n))
    w = list(range(n))
    for i in range(200):
        w.append([i])
        assert m.grow([i]) == len(w)
        if more:
            if i % 5 == 0: assert l[-1] == [i] and len(l) == len(w)
            if i % 7 == 0: l[0] = w[0] = i
            if i % 11 == 0: m.poke(1, "p%d" % i); w[1] = "p%d" % i
            if i % 13 == 0: del l[2], w[2]
            if i % 17 == 0: assert m.peek() == tuple(w)
            if i % 40 == 9: l.sort(key=str); w.sort(key=str)
            if i % 60 == 11: m.poke(len(w) - 1, i); w[-1] = i; assert l[-1] == i
        elif i % 50 == 0:
            assert l == w
    assert l == w == list(m.peek())
    m.start()
for n in 3, 4, 5, 60, 64, 300:
    grows(n, False); grows(n, True)
"#;

/// Lists of any length that C keeps while either side writes in them, types in
/// C over dictionaries and lists, and which class C sees that an object has.
const WHAT_C_KEEPS_AND_SEES: &str = r#"
import _values as m, gc, io, random, sys, tempfile, types, weakref
q = m.seq
class Dies:
    pass
def lists_that_c_keeps(count, size, seed, turns):
    rnd = random.Random(seed)
    lists = [[(i, j) for j in range(size)] for i in range(count)]
    want = [list(l) for l in lists]
    m.keep(*lists)
    def look(k): return lists[rnd.randrange(count)]
    for turn in range(turns):
        i = rnd.randrange(count)
        l, w, how = lists[i], want[i], rnd.randrange(14)
        for x in (l, w):
            if how == 0: x.append(turn)
            if how == 1 and x: x.pop()
            if how == 2 and x: x[len(x) // 2] = turn
            if how == 3: x.insert(1, turn)
            if how == 4: x[1:3] = [turn, turn, turn]
            if how == 5: x.sort(key=repr)
            if how == 6: x.reverse()
            if how == 7 and turn % 5 == 0: x.clear()
            if how == 8: x += [turn, str(turn)]
            if how == 9 and x: del x[0]
        if how == 10 and w:
            q("slot", l, len(w) - 1, 0, turn); w[-1] = turn
        if how == 11:
            q("over", look, 3)
        if how == 12:
            q("over", lambda k: l.append(k), 3); w += [0, 1, 2]
        i = rnd.randrange(count)
        assert q("items", lists[i], 0) == tuple(want[i]), (count, size, seed, turn)
        if turn % 16 == 0:
            assert lists == want
    assert lists == want and [q("items", l, 0) for l in lists] == [tuple(w) for w in want]
    one = Dies(); dead = weakref.ref(one)
    lists[0].append(one)
    q("items", lists[0], 0)
    del lists[0][-1], one
    q("items", lists[0], 0)
    gc.collect()
    assert dead() is None
    m.keep()
for count, size in (1, 5), (3, 70), (40, 3), (40, 200), (2, 3000):
    for seed in range(4):
        lists_that_c_keeps(count, size, seed, 200)
# A dictionary and a list with more to them.
def over(cls, fill):
    was = m.over()
    a = cls(); a.more = Dies(); fill(a, 1)
    dead = weakref.ref(a.more)
    assert m.over() == was + 1 and a.more is dead()
    gc.collect(); gc.collect()
    assert a.more is dead() and len(a) == 1
    del a
    assert dead() is None and m.over() == was
    for ring in range(3):
        a = cls(); more = Dies(); dead = weakref.ref(more); a.more = more
        if ring == 0: more.back = a
        if ring == 1: fill(a, a)
        if ring == 2: b = cls(); fill(a, b); b.more = a; del b
        del more
        gc.collect()
        assert dead() is not None
        del a
        gc.collect(); gc.collect()
        assert dead() is None and m.over() == was, (cls, ring, m.over(), was)
over(m.Table, lambda d, v: d.__setitem__("k", v))
over(m.Rack, lambda l, v: l.append(v))
class Under(m.Table): pass
over(Under, lambda d, v: d.__setitem__("k", v))
assert m.Table(a=1) == {"a": 1} and m.Rack("ab") == ["a", "b"] and Under({1: 2})[1] == 2
# The class that an object says it has is the one that C sees.
d = {1: 2}
def gen(): yield
async def coro(): pass
running = coro()
with tempfile.TemporaryFile() as raw, tempfile.TemporaryFile("w+") as text:
    for o in (raw, text, text.buffer, io.StringIO(), io.BytesIO(), sys, types.SimpleNamespace(), types.MappingProxyType(d),
              d.keys(), d.values(), d.items(), list[int], int | str, d, [], (), {1}, frozenset(), 1, 1.5, 2j, "s", b"b",
              bytearray(), None, ..., NotImplemented, True, slice(1), range(2), memoryview(b"m"), len, gen, gen(),
              running, Dies, Dies(), int, type, property(len), classmethod(len), staticmethod(len),
              weakref.ref(Dies), KeyError("x"), m, m.Num, m.Table(), m.Rack(), Under()):
        assert q("typed", o, 0) is type(o), (o, q("typed", o, 0))
running.close()
# An attribute that isn't there is reported for the object that lacks it.
class Named:
    def __init__(self, name): self.name = name
for kind in Dies, Named:
    got = []
    for i in range(6):
        o = kind() if kind is Dies else kind(i)
        for name in ("absent", "missing"):
            try: m.api("getattr", o, name)
            except AttributeError as e: got.append(e); assert e.obj is o and e.name == name
            else: raise AssertionError("found")
            assert str(got[-1]) == "%r object has no attribute %r" % (kind.__name__, name)
    assert len(set(map(id, got))) == 12
    e = weakref.ref(got[0].obj); del o; got.clear(); gc.collect()
    assert e() is None
"#;

/// The functions of strings, which answer from the characters that C has:
/// strings of every width, with parts that are wider and narrower.
const TEXT_BY_ITS_CHARACTERS: &str = r#"
import gc, sys, weakref
from itertools import product
class S(str): pass
long = "the quick brown fox jumps over the lazy dog, and then some more of it: "
texts = ["", "a", "ab", "abcabcab", "\xe9", "a\xe9b\xe9", "caf\xe9 \xe9 au lait", "\u4f60\u597d a\u4f60\u597d", "\u0101b\u0101",
         "\U0001f600", "x\U0001f600y\u4f60\U0001f600", "\ud800", "a\udc00b\ud800", long, long * 3 + "\xff", long + "\u4e4e\u4e4e\u4e4e",
         "\U0001f600" + long, "\u4e2d" * 70, S("sub\xe9sub"), S("sub"), " a  b\tc ", "l1\r\nl2\nl3\r\x0bl4\u2028l5", "\0nul\0"]
parts = ["", "a", "b", "ab", "\xe9", "\u4f60", "\u4f60\u597d", "\U0001f600", "\ud800", "the", "it: ", "\u4e4e\u4e4e", "\u4e2d\u4e2d", S("sub"), "sub", " ", "\u2e4e"]
def form(s):
    top = ord(max(s, default="a"))
    return (s, 1 if top < 256 else 2 if top < 65536 else 4, int(top < 128), len(s))
def ends(n):
    return sorted({0, 1, 2, n - 1, n, n + 3, -1, -2, -n, -n - 2, sys.maxsize})
big = sys.maxsize
for s in texts:
    n = len(s)
    for i, j in product((0, 1, 2, n - 1, n, n + 3), (0, 1, 2, n - 1, n, n + 3, big)):
        if i >= 0 and j >= 0:
            assert m.chars("substring", s, None, None, i, j) == form(s[i:j]), (s, i, j)
    for i in range(-n, n):
        assert m.chars("item", s, None, None, i) == form(s[i])
    for i in (n, -n - 1)[:2 - isinstance(s, S)]:
        assert raised(m.chars, "item", s, None, None, i) == ("IndexError", "string index out of range")
    assert m.chars("from_object", s) == form(str(s)) and type(m.chars("from_object", s)[0]) is str
    assert m.chars("identifier", s) == s.isidentifier(), s
    assert m.chars("splitlines", s, None, None, 0, 0, 0) == s.splitlines(), s
    assert m.chars("splitlines", s, None, None, 0, 0, 1) == s.splitlines(True), s
    for most in (-1, 0, 1, 2):
        assert m.chars("split", s, None, None, most) == s.split(None, most), s
        assert m.chars("rsplit", s, None, None, most) == s.rsplit(None, most), s
    for k in (1, 2, 4):
        for off in (0, 1):
            if s and ord(max(s)) >= 1 << 8 * k:
                continue
            assert m.chars("units", str(s), None, None, off, 0, k) == form(s), (s, k)
    try:
        coded = s.encode()
    except UnicodeEncodeError:
        coded = b"?"
    for with_ in (coded, b"", b"a", b"abcabcab", coded + b"x", coded[:-1], b"\xe9", b"\xff\xfe"):
        cut = with_.split(b"\0")[0]
        assert m.chars("equal_utf8", s, with_) == (cut == coded and "\ud800" not in s and "\udc00" not in s), (s, with_)
        assert m.chars("equal_utf8_n", s, with_) == (with_ == coded and "\ud800" not in s and "\udc00" not in s), (s, with_)
        with_ = cut.decode("latin-1")
        assert m.chars("with_ascii", s, cut) == (s > with_) - (s < with_), (s, cut)
    for i in range(0, n + 3):
        if n < 12:
            assert list(m.chars("resize", str(s), None, None, i)) == list(s[:i] + "." * (i - n))
    if n:
        assert m.chars("used", s, s[1:], None, 1) == ({s[1:]: True}, True, s[1:], s[1:])
    for t in texts + parts:
        assert m.chars("concat", s, t) == form(s + t), (s, t)
        assert m.chars("append", str(s), str(t)) == form(s + t), (s, t)
        assert m.chars("compare", s, t) == (s > t) - (s < t), (s, t)
        for op, want in enumerate((s < t, s <= t, s == t, s != t, s > t, s >= t)):
            assert m.chars("rich", s, t, None, 0, 0, op) is want, (s, t, op)
        assert m.chars("contains", s, t) == (t in s), (s, t)
        assert m.chars("contains", s * 2, t) == (t in s * 2), (s, t)
    for t in parts:
        for i, j in product(ends(n), ends(n)):
            assert m.chars("find", s, t, None, i, j, 1) == s.find(t, i, j), (s, t, i, j)
            assert m.chars("find", s, t, None, i, j, -1) == s.rfind(t, i, j), (s, t, i, j)
            assert m.chars("tailmatch", s, t, None, i, j, 1) == s.endswith(t, i, j), (s, t, i, j)
            assert m.chars("tailmatch", s, t, None, i, j, -1) == s.startswith(t, i, j), (s, t, i, j)
            assert m.chars("count", s, t, None, i, j) == s.count(t, i, j), (s, t, i, j)
            if len(t) == 1:
                assert m.chars("find_char", s, t, None, i, j, 1) == s.find(t, i, j)
                assert m.chars("find_char", s, t, None, i, j, -1) == s.rfind(t, i, j)
        for by in ("", "x", "\xe9\xe9", "\u4f60", t):
            for most in (-1, 0, 1, 2):
                assert m.chars("replace", s, t, by, most) == form(s.replace(t, by, most)), (s, t, by, most)
        if t:
            for most in (-1, 0, 1, 2):
                assert m.chars("split", s, t, None, most) == s.split(t, most), (s, t, most)
                assert m.chars("rsplit", s, t, None, most) == s.rsplit(t, most), (s, t, most)
            assert m.chars("partition", s, t) == s.partition(t), (s, t)
            assert m.chars("partition", s, t, None, 0, 0, 0) == s.rpartition(t), (s, t)
        else:
            for f in ("split", "rsplit", "partition"):
                assert raised(m.chars, f, s, t) == ("ValueError", "empty separator")
for by in (*parts, None):
    space = " " if by is None else by
    for these in ([], ["a"], ["a", "\xe9"], texts, [""] * 5, [long] * 4, ("\u4f60",) * 3, {"k": 1, "v": 2}, (c for c in "abc"), "\xe9t\xe9"):
        want = list(these)
        if not isinstance(these, (list, tuple, dict, str)):
            these = iter(want)
        assert m.chars("join", by, these) == form(space.join(want)), (by, want)
# A string that nothing is done to is itself.
for s in ("some text", "caf\xe9 " * 20, "\u4f60\u597d" * 40):
    assert m.chars("substring", s)[0] is s and m.chars("from_object", s)[0] is s
    assert m.chars("concat", s, "")[0] is s and m.chars("concat", "", s)[0] is s
    assert m.chars("replace", s, "zzz", "y", -1)[0] is s and m.chars("join", ", ", [s])[0] is s
# Where the characters go in C's own.
for s, k in (("abcdef", 6), ("a\xe9", 2), ("\u4f60\u597d", 2), ("a\U0001f600", 2)):
    n = len(s)
    for size in range(0, 8):
        whole, got, room = m.chars("wide", s, None, None, size)
        units = len(s.encode("utf-16-le")) // 2 if sys.platform == "win32" else n
        assert whole == units + 1 and got == min(units, size)
        assert size > units or room[size:] == "~" * (8 - size)
        assert size <= units or room == s + "\0" + "~" * (7 - units)
    assert m.chars("ucs4", s, None, None, n + 1, 0, 1) == (s + "\0", s + "\0")
    assert m.chars("ucs4", s, None, None, n, 0, 0) == (s, s + "\0")
    assert raised(m.chars, "ucs4", s, None, None, n, 0, 1) == ("SystemError", "string is longer than the buffer")
assert m.chars("write", "a", "bcd", ".", 1, 6, 9) == (6, 3, ".bcd..")
assert m.chars("write", "\xe9", "bcd", "\xe8", 1, 5, 2) == (5, 2, "\xe8bc\xe8\xe8")
assert m.chars("write", "\u4f60", "b\xe9\u597d", "\u4f60", 3, 6, 3) == (6, 3, "\u4f60\u4f60\u4f60b\xe9\u597d")
assert m.chars("write", "\U0001f600", "b\xe9\U0001f601", "z", 0, 4, 3) == (4, 3, "b\xe9\U0001f601z")
assert raised(m.chars, "write", "a", "bcd", ".", 4, 6, 9) == ("SystemError", "Cannot write 3 characters at 4 in a string of 6 characters")
assert raised(m.chars, "write", "a", "bcd", ".", 1, 6, -1) == ("SystemError", "how_many cannot be negative")
assert raised(m.chars, "write", "a", "\xe9", ".", 1, 6, 1)[0] == "SystemError"
assert raised(m.chars, "write", "a", "b", "\xe9", 1, 6, 1) == ("ValueError", "fill character is bigger than the string maximum character")
shared = "".join(["sh", "ared"])
assert raised(m.chars, "copy_into", shared, "x") == ("SystemError", "Cannot modify a string currently used")
assert raised(m.chars, "copy_into", shared, "x", None, 2) == ("IndexError", "string index out of range")
assert raised(m.chars, "fill_into", shared) == ("SystemError", "Cannot modify a string currently used")
assert shared == "shared"
# What is no string.
assert raised(m.chars, "substring", "abc", None, None, -1) == ("IndexError", "string index out of range")
assert raised(m.chars, "concat", "a", 1) == ("TypeError", 'can only concatenate str (not "int") to str')
assert raised(m.chars, "concat", 1, "a") == ("TypeError", "must be str, not int")
assert raised(m.chars, "from_object", 1) == ("TypeError", "Can't convert 'int' object to str implicitly")
assert raised(m.chars, "contains", "a", 1) == ("TypeError", "'in <string>' requires string as left operand, not int")
assert raised(m.chars, "compare", "a", 1) == ("TypeError", "Can't compare str and int")
assert m.chars("rich", "a", 1) is NotImplemented and m.chars("identifier", "") == 0
for f in ("find", "count", "tailmatch", "split", "rsplit", "partition", "replace"):
    assert raised(m.chars, f, "abc", 1, "x") == ("TypeError", "must be str, not int"), f
assert raised(m.chars, "join", 1, ["a", "b"]) == ("TypeError", "separator: expected str instance, int found")
assert raised(m.chars, "join", ",", ["a", 1]) == ("TypeError", "sequence item 1: expected str instance, int found")
assert raised(m.chars, "join", ",", 1) == ("TypeError", "can only join an iterable")
assert raised(m.chars, "bad_kind", "", None, None, 1, 0, 3) == ("SystemError", "invalid kind")
assert raised(m.chars, "bad_kind", "", None, None, -1, 0, 1) == ("ValueError", "size must be positive")
for b in (b"", b"a", b"\x00\xff\x80" * 30):
    for i in range(-len(b), len(b)):
        assert m.chars("bytes_item", b, None, None, i) == b[i]
    assert raised(m.chars, "bytes_item", b, None, None, len(b)) == ("IndexError", "index out of range")
# Tuples of any length, and what is in them when they go.
class Thing: pass
for n in (0, 1, 2, 8, 9, 10, 40, 1000):
    things = [Thing() for i in range(n)]
    dead = [weakref.ref(t) for t in things]
    a, b, c, d = m.chars("tuples", things)
    assert a == b == d == tuple(things) and c == a[1:] and type(a) is type(c) is tuple
    a = b = c = d = None
    m.chars("tuples", things)
    things.clear()
    gc.collect()
    assert not any(r() for r in dead)
"#;

/// Objects that C has twice, which are one object to it: `x is y` in
/// compiled code compares two pointers.
const ONE_OBJECT_FOR_C: &str = r#"
import collections, functools, gc, io, itertools, re, threading, types, weakref
def f(): pass
class C:
    __slots__ = ("slot", "__weakref__")
    def g(self): pass
    @staticmethod
    def s(): pass
    @classmethod
    def c(cls): pass
    @property
    def p(self): pass
async def co(): pass
async def ag(): yield
def cell():
    x = 1
    return (lambda: x).__closure__[0]
d = {"a": 1}
def objects():
    c = co(); c.close()
    return [
        f, C.g, C().g, C.__dict__["s"], C.__dict__["c"], C.__dict__["p"], C.slot, C, C(), Num(1.0), Num(1.0).item,
        (i for i in ()), iter([1]), iter("ab"), c, ag(), len, [].append, re, f.__code__, cell(), int.__add__, str.upper,
        (1).__add__, range(5), memoryview(b"x"), slice(1, 2), 1j, 10**30, 1.5, "a text", b"bytes", bytearray(b"b"),
        [1], {1: 2}, {1}, frozenset([1]), (1, 2, f), (3, 4), (), d.keys(), d.items(), C.__dict__, enumerate([]),
        map(f, []), itertools.count(), re.compile("a"), types.SimpleNamespace(), list[int], int | str, io.StringIO(),
        threading.Lock(), functools.partial(f), collections.deque(), collections.OrderedDict(),
    ]
def one(n):
    for i in range(n):
        for v in objects():
            assert m.seq("one", v, v) is True, v
            if type(v) not in (int, float, complex):
                assert m.seq("one_read", [v, v], 0) == m.seq("one_read", (v, v), 0) == 3, v
            r = m.api("getattr", types.SimpleNamespace(v=v), "v")
            assert r is v or type(v) in (int, float, complex), v
one(120)
# And two of a kind are two.
def two(n):
    for i in range(n):
        for a, b in zip(objects(), objects()):
            if a is not b and type(a) not in (int, float, complex, str, bytes, range, slice):
                assert m.seq("one", a, b) is False, (a, b)
two(60)
# What C read from a class before: another function there is another, and the
# one that was there goes.
class K:
    def run(self): return 1
first = weakref.ref(K.run)
def reads(n, want):
    for i in range(n):
        g = m.api("getattr", K, "run")
        assert g is K.run and g(None) == want
reads(300, 1)
K.run = lambda self: 2
reads(300, 2)
gc.collect()
assert first() is None
del K.run
assert raised(m.api, "getattr", K, "run")[0] == "AttributeError"
class L(K):
    def run(self): return 3
K.run = L.run
reads(100, 3)
assert m.api("getattr", L, "run") is L.run is K.run
"#;

/// Methods of a type in C that are called through the type, however they are,
/// and docstrings that C changes.
const METHODS_THROUGH_THEIR_CLASS: &str = r#"
import _values as m
from functools import partial
plus, item = Num.plus, Num.item
def calls(n):
    for i in range(n):
        a, b = Num(1.5), Num(2.5)
        assert item(a) == 1.5 and Num.item(b) == 2.5
        args = (a, i, 2.0)
        assert plus(*args).item() == Num.plus(*args).item() == i + 3.5 and plus(a, *(i,)).item() == i + 1.5
        assert plus(*args, **{}).item() == i + 3.5 and plus(*[b]).item() == 2.5
        assert list(map(item, (a, b, a))) == [1.5, 2.5, 1.5] and max(a, b, key=item) is b
        assert [x.item() for x in map(plus, (a, b), (i, i))] == [i + 1.5, i + 2.5]
        assert partial(item, b)() == partial(plus, b)(1).item() - 1 == 2.5
def fails(n):
    for i in range(n):
        for call in (lambda: item(5), lambda: item(*(5,)), lambda: list(map(item, (Num(1.0), 5))),
                     lambda: item(*(None,), **{}), lambda: plus(*(object(), 1)), lambda: plus(None, 1),
                     lambda: item(Num), lambda: item(*(Num,)), lambda: partial(item, "x")()):
            kind, text = raised(call)[:2]
            assert kind == "TypeError" and "doesn't apply to" in text, (kind, text)
        for call in (lambda: item(), lambda: item(*()), lambda: plus(*(), **{}), lambda: partial(plus)()):
            kind, text = raised(call)[:2]
            assert kind == "TypeError" and "needs an argument" in text, (kind, text)
        assert raised(lambda: item(Num(1.0), 2))[0] == raised(lambda: item(*(Num(1.0), 2)))[0] == "TypeError"
        assert raised(lambda: item(*(Num(1.0),), **{"k": 2}))[0] == "TypeError"
calls(400); fails(100); calls(100)
f = m.message
def docs(n):
    for i in range(n):
        text = None if i % 4 == 3 else "text %d" % (i // 2)
        m.seq("doc", "message", text)
        assert f.__doc__ == getattr(f, "__doc__") == getattr(m.message, "__doc__", 5) == text, (i, f.__doc__)
        assert (f.__doc__, m.compared.__doc__) == (text, None)
docs(300)
m.seq("doc", "message", "message(k, v)\n--\n\nWhat it says.")
assert f.__doc__ == "What it says." and f.__text_signature__ == "(k, v)"
m.seq("doc", "message", None)
"#;

/// Functions of the stable ABI that few extensions call, by the names that
/// older headers give them, and the locks that C makes.
const KEYS_THAT_C_HASHES: &str = r#"
import gc, sys

api, N, F = m.api, m.Num, m.Full
make = m.seq

def tried(f, *args):
    try:
        return f(*args)
    except Exception as e:
        return type(e).__name__, str(e)

class P:
    """Hashed and compared by Python code, which says so."""
    def __init__(self, n): self.n = n
    def __hash__(self): log.append("hash"); return self.n % 4
    def __eq__(self, other):
        log.append("eq")
        return isinstance(other, P) and self.n == other.n
log = []

# (Those of the first line and of the second are equal in pairs, and N(4) and
# N(4.5) have the same hash.)
def keys():
    n, f = N(7), F(2)
    return [N(1), N(4), N(4.5), n, f, (N(1), "a"), (n, f), (N(4),), (N(4.5),), P(3), (P(3), n), ((N(1),),),
            (1, "b", None, True), make("tuple_of", (1, N(1), "c")), object, (object, 1.5), frozenset((n,)),
            (), 2.5, "text", 12, (frozenset((N(4),)), f)]

def same(a, b):
    return a is b or a == b

for made in (lambda x: x), (lambda x: make("tuple_of", x) if type(x) is tuple else x):
    k1, k2 = [made(k) for k in keys()], [made(k) for k in keys()]
    mates = []
    for a in k1:
        found = [i for i, b in enumerate(k2) if hash(a) == hash(b) and same(a, b)]
        mates.append(found[0] if found else None)
    assert mates.count(None) == 3, mates
    d, s, by_python = {}, set(), {}
    for i, k in enumerate(k1):
        assert api("hash", k) == hash(k)
        assert api("dict_has", d, k) == 0 and api("set_has", s, k) == 0
        assert api("dict_set", d, k, i) == 0 and api("set_add", s, k) == 0
        by_python[k] = i
        assert api("dict_has", d, k) == 1 and api("set_has", s, k) == 1
    assert len(d) == len(s) == len(k1)
    assert list(d.items()) == list(by_python.items())
    assert all(k in d and d[k] == i and k in s for i, k in enumerate(k1))
    frozen = api("frozen_new", k1)
    assert frozen == s == set(k1) == api("set_new", k1) == api("set_new", tuple(k1)) == api("set_new", iter(k1))
    # Equal ones, that aren't the same.
    for i, k in enumerate(k2):
        there = k in by_python
        assert api("dict_has", d, k) == there and api("set_has", s, k) == there, k
        assert api("set_has", frozen, k) == there
        assert make("in", d, k) == there and make("in", s, k) == there and make("in", frozen, k) == there
        if there:
            assert make("get", d, k) == by_python[k] == api("dict_get", d, k)
            assert api("dict_set", d, k, "new") == 0 and d[k] == "new"
            assert make("set", d, k, "newer") == 0 and d[k] == "newer"
            api("set_add", s, k)
        else:
            assert tried(make, "get", d, k)[0] == "KeyError"
        assert len(d) == len(s) == len(k1)
    # The key that was there first stays.
    assert all(a is b for a, b in zip(d, k1))
    for i, k in enumerate(k2):
        n = len(s)
        api("set_discard", s, k)
        assert len(s) == n - (k in by_python)
        if k in by_python:
            assert make("del", d, k) == 0 and k not in d
        else:
            assert tried(make, "del", d, k)[0] == "KeyError"
    assert set(d) == s and len(s) == mates.count(None)

# How often a method runs.
def counted(f, *args):
    del log[:]
    r = f(*args)
    return r, log.copy()
d = {P(3): 1, N(1): 2, (P(5), N(2)): 3}
s = set(d)
h, e = "hash", "eq"
assert counted(api, "dict_has", d, P(3)) == (1, [h, e]) and counted(api, "dict_has", d, P(4)) == (0, [h])
assert counted(api, "set_has", s, P(3)) == (1, [h, e]) and counted(api, "set_has", s, (P(5), N(2))) == (1, [h, e])
assert counted(api, "set_has", s, (P(5), N(3))) == (0, [h]) and counted(api, "dict_has", d, N(1)) == (1, [])
assert counted(api, "dict_set", d, (P(5), N(2)), 4)[1] == [h, e] and d[P(5), N(2)] == 4
assert counted(api, "set_add", s, (P(10), N(2)))[1] == [h] and len(s) == 4

# Keys that have no hash, and comparisons that raise.
for bad, name, said in ([], "list", "list"), ({}, "dict", "dict"), ((N(1), []), "tuple", "list"), \
        ((1, (2, {3})), "tuple", "set"), (make("tuple_of", ([],)), "tuple", "list"):
    e = f"cannot use '{name}' as a dict key (unhashable type: '{said}')"
    for f, args in ("dict_has", (d, bad)), ("dict_set", (d, bad, 1)), ("dict_del", (d, bad)):
        assert tried(api, f, *args) == ("TypeError", e), (f, tried(api, f, *args))
    assert tried(make, "get", d, bad) == ("TypeError", e) and tried(make, "set", d, bad, 1) == ("TypeError", e)
    e = f"cannot use '{name}' as a set element (unhashable type: '{said}')"
    for f, args in ("set_has", (s, bad)), ("set_add", (s, bad)), ("set_discard", (s, bad)), \
            ("set_new", ([bad],)), ("frozen_new", (iter([1, bad]),)), ("set_has", (frozenset(s), bad)):
        assert tried(api, f, *args) == ("TypeError", e), (f, tried(api, f, *args))
    assert tried(api, "hash", bad) == ("TypeError", f"unhashable type: '{said}'")
unlucky = N(13.5), N(13)
d, s = {unlucky[0]: 1}, {unlucky[0]}
for f, args in ("dict_has", (d, unlucky[1])), ("dict_set", (d, unlucky[1], 2)), ("set_has", (s, unlucky[1])), \
        ("set_add", (s, unlucky[1])), ("set_discard", (s, unlucky[1])), ("set_new", (list(unlucky),)), \
        ("set_has", (frozenset(s), (unlucky[1]))), ("dict_has", ({(unlucky[0],): 1}, (unlucky[1],))):
    assert tried(api, f, *args) == ("ValueError", "unlucky"), (f, tried(api, f, *args))
assert len(d) == len(s) == 1

# A comparison that changes the table.
class Clears:
    def __init__(self, n, of): self.n, self.of = n, of
    def __hash__(self): return 1 + self.n
    def __eq__(self, other):
        if self.of:
            self.of.clear()
        return False
for f, table in ("dict_has", {}), ("set_has", set()):
    k = Clears(5, table)
    if f == "dict_has":
        table[k] = 1
    else:
        table.add(k)
    assert api(f, table, N(5)) == 0 and not table
table = set()
table.add(Clears(5, table))
api("set_add", table, N(5))
assert table == {N(5)}

# The hash of a tuple that C fills.
t = make("tuple_of", (1, 2))
assert api("hash", t) == hash((1, 2)) == hash(t)
deep = ()
for _ in range(200):
    deep = make("tuple_of", (deep, 1))
again = ()
for _ in range(200):
    again = (again, 1)
assert api("hash", deep) == hash(again) and api("dict_has", {again: 1}, deep) == 1
x = object()
before = sys.getrefcount(x)
key = N(3), x
d, s = {}, set()
for _ in range(50):
    key = make("tuple_of", (N(3), x))
    api("dict_set", d, key, x)
    api("set_add", s, key)
    assert api("dict_get", d, (N(3), x)) is x and make("get", d, key) is x and api("set_has", s, (N(3), x)) == 1
assert len(d) == len(s) == 1
del d, s, key
gc.collect()
assert sys.getrefcount(x) == before
"#;

const SEQUENCES_AND_THEIR_COPIES: &str = r#"
import gc, sys

q = m.seq

def tried(f, *args):
    try:
        r = f(*args)
    except Exception as e:
        return type(e).__name__, str(e)
    return type(r).__name__, r

class Odd:
    """Compares by a method."""
    def __init__(self, n): self.n = n
    def __eq__(self, other): return isinstance(other, Odd) and self.n == other.n
    def __lt__(self, other): return self.n < other.n
    def __hash__(self): return hash(self.n)
    def __repr__(self): return f"Odd({self.n})"

class Bad:
    def __eq__(self, other): raise KeyError("no")
    __hash__ = None
    def __repr__(self): return "Bad()"

class L(list): pass
class T(tuple): pass
class D(dict): pass
class Miss(dict):
    def __missing__(self, key): return ("missed", key)
class Own(dict):
    def __getitem__(self, key): return ("own", key)
    def __contains__(self, key): return True
    def __setitem__(self, key, value): dict.__setitem__(self, key, ("set", value))
class In:
    """Has in-place operators of its own."""
    def __iadd__(self, other): return ("iadd", other)
    def __add__(self, other): return ("add", other)
class Right:
    def __radd__(self, other): return ("radd", list(other))
    def __repr__(self): return "Right()"

nan = float("nan")
inner = [1, [2]]
sizes = [], [1], ["a", None], [1, 2.5, "c", None, True], list(range(12)), [inner, inner, (1, inner)], \
    [Odd(i) for i in range(9)], [nan, 1], ["x" * i for i in range(70)]

# Both sides of a list that stays with C: what Python has, and the macros.
def agree(l, wanted):
    assert l == wanted and list(q("items", l)) == wanted, (l, q("items", l), wanted)
    assert all(a is b for a, b in zip(l, q("items", l))), l

def kinds(items):
    """The items as lists and tuples of Python's and of C's."""
    yield list(items)
    yield tuple(items)
    yield q("list_of", items)
    yield q("tuple_of", items)
    held = list(items)
    keep.append(held)
    m.op("in", held, 0)
    yield held

keep = []
bounds = -70, -3, -1, 0, 1, 2, 5, 11, 100
for items in sizes:
    for s in kinds(items):
        t = type(s)
        assert q("list", s) == items and type(q("list", s)) is list
        assert q("tuple", s) == tuple(items) and type(q("tuple", s)) is tuple
        assert (q("tuple", s) is s) == (t is tuple)
        for i in bounds:
            for j in bounds:
                assert q("slice", s, i, j) == s[i:j] and type(q("slice", s, i, j)) is t, (s, i, j)
                if t is list:
                    lo = max(0, min(i, len(s)))
                    assert q("list_slice", s, i, j) == s[lo:max(lo, j)]
            assert q("repeat", s, i % 5) == s * (i % 5)
        assert q("repeat", s, -2) == s * 0
        for other in kinds([0, "z"]):
            if type(other) is t:
                assert q("concat", s, other) == s + other and type(q("concat", s, other)) is t
            else:
                assert tried(q, "concat", s, other) == tried(lambda: s + other)
        for x in items + [Odd(3), Odd(99), 1.0, "nothing", None, (1, inner)]:
            assert q("in", s, x) == (x in s), (s, x)
            assert q("count", s, x) == s.count(x)
            if x in s:
                assert q("index", s, x) == s.index(x)
            else:
                assert tried(q, "index", s, x) == ("ValueError", "sequence.index(x): x not in sequence")

for f in "in", "count", "index":
    assert tried(q, f, [1, Bad(), 2], 5) == ("KeyError", "'no'")
    if f != "count":
        assert q(f, [5, Bad()], 5) == (f == "in")
    assert q(f, iter("abc"), "b") == 1 and q(f, {"b": 1}, "b") == (0 if f == "index" else 1)
    assert tried(q, f, 5, 5)[0] == "TypeError"
assert tried(q, "count", 5, 5)[1] == "argument of type 'int' is not iterable"
assert q("in", "abcd", "bc") == 1 and q("in", "abcd", "db") == 0 and q("in", b"abc", b"b") == 1
assert tried(q, "in", "abcd", 5) == ("TypeError", "'in <string>' requires string as left operand, not int")
assert q("in", {1, 2}, 2) == 1 and q("in", frozenset((1, frozenset((2,)))), {2}) == 1
assert tried(q, "in", {1}, [1])[0] == "TypeError" and tried(q, "in", {1: 2}, [1])[0] == "TypeError"
assert q("in", {1: 2}, 1) == 1 and q("in", {1: 2}.values(), 2) == 1 and q("in", range(5), 4) == 1

# A comparison that changes the list.
class Drops:
    def __init__(self, l): self.l = l
    def __eq__(self, other):
        self.l.clear()
        return False
l = []
l += [Drops(l), Drops(l), 1, 2, 3]
assert q("in", l, 9) == 0 and l == []

# Comparisons.
some = [None, 1, 1.0, "a", Odd(1), Odd(1), Odd(2), object, object(), Right, [], (), [1], (1,), [1, 2],
        [1, [2]], [1, [2, 3]], (1, "a"), (1, "b"), ("a", None), ("a", None, 2), [Odd(1)], [Odd(2)],
        L([1]), T((1,)), nan, [nan], (nan,), {1: 2}, {1}, q("list_of", [1, 2]), q("tuple_of", (1, "a"))]
import operator
for a in some:
    for b in some:
        for op, f in enumerate((operator.lt, operator.le, operator.eq, operator.ne, operator.gt, operator.ge)):
            got, wanted = tried(q, "compare", a, b, op), tried(f, a, b)
            if wanted[0] == "bool":
                # (The same object is equal to itself where only that is asked.)
                assert got[1][0] is wanted[1], (a, b, f, got)
                assert got[1][1] or a is b, (a, b, f, got)
            else:
                assert got == wanted, (a, b, f, got, wanted)
assert tried(q, "compare", [1, Bad()], [1, 2], 2) == ("KeyError", "'no'")
assert q("compare", [Bad()], [Bad(), 1], 3) == (True, True)
deep = []
deep.append(deep)
other = [deep]
assert tried(q, "compare", [deep], [[[other]]], 0)[0] in ("RecursionError", "tuple")

# Slices stored in lists of each kind and length, with both sides told.
for items in sizes:
    for how in range(3):
        for i, j in (0, 0), (0, 1), (1, 1), (1, 3), (0, 100), (3, 2), (100, 100), (-5, 2):
            for new in None, [], [7], ("p", "q", inner), list(range(20)):
                l = list(items) if how else q("list_of", items)
                if how == 2:
                    keep.append(l)
                    m.op("in", l, 0)
                wanted = list(items)
                lo = max(0, min(i, len(l)))
                hi = max(lo, min(j, len(l)))
                wanted[lo:hi] = new or []
                r = q("list_store", l, i, j) if new is None else q("list_store", l, i, j, new)
                assert r == 0
                agree(l, wanted)
                l.append("more")
                agree(l, wanted + ["more"])
                l = list(items)
                wanted = list(items)
                wanted[i:j] = new or []
                r = q("store", l, i, j) if new is None else q("store", l, i, j, new)
                agree(l, wanted)
        l = list(items) if how else q("list_of", items)
        if l:
            q("del", l, 0)
            agree(l, items[1:])
            q("del", l, slice(0, 2))
            agree(l, items[3:])
        assert tried(q, "del_item", l, 500) == ("IndexError", "list assignment index out of range")
        while l:
            q("del_item", l, -1)
            agree(l, items[3:3 + len(l)])
        l = list(items)
        assert q("list_clear", l) == 0
        agree(l, [])
        l = q("list_of", items)
        assert q("list_extend", l, l) == 0
        agree(l, items * 2)
        for more in (), (1,), [2, inner], range(3), iter("ab"), {3: 4}:
            wanted = list(l) + (["a", "b"] if hasattr(more, "__next__") else list(more))
            assert q("list_extend", l, more) == 0
            agree(l, wanted)
        q("list_reverse", l)
        agree(l, wanted[::-1])
        assert q("list_tuple", l) == tuple(wanted[::-1])
l = [1, 2, 3]
q("list_store", l, 1, 2, l)
agree(l, [1, 1, 2, 3, 3])
assert tried(q, "list_store", (1,), 0, 1, [])[0] == "SystemError"
assert tried(q, "list_slice", (1,), 0, 1)[0] == "SystemError"
assert tried(q, "list_store", l, 0, 1, 5)[0] == "TypeError"
s = L([1, 2, 3])
assert q("list_store", s, 0, 1, ["a", "b"]) == 0 and s == ["a", "b", 2, 3] and type(s) is L
assert q("list_slice", s, 1, 3) == ["b", 2] and type(q("list_slice", s, 1, 3)) is list

# What goes with the items that are taken out.
class Gone:
    def __init__(self, l): self.l = l
    def __del__(self): log.append(len(self.l))
log = []
l = []
l += [Gone(l), 1, Gone(l), 2]
q("list_store", l, 0, 3)
assert log == [1, 1] and l == [2], (log, l)
x = object()
before = sys.getrefcount(x)
l = q("list_of", [x] * 6)
for s in (l, tuple(l)):
    q("slice", s, 1, 3), q("concat", s, s), q("repeat", s, 3), q("in", s, 5), q("tuple", s), q("list", s)
q("list_extend", l, l)
q("list_store", l, 2, 5, [x, x])
q("del", l, 0)
q("repeat_in", l, 2)
q("list_clear", l)
del l, s
assert sys.getrefcount(x) == before

# In place.
def in_place(f, make, *args):
    got, wanted = [], []
    a = make()
    r = tried(q, f, a, *args)
    return r[0], r[1], r[1] is a, a
def as_python(op, make, *args):
    a = first = make()
    try:
        exec(f"a {op}= b", scope := {"a": a, "b": args[0]})
        a = scope["a"]
    except Exception as e:
        return type(e).__name__, str(e), False, first
    return type(a).__name__, a, a is first, first
makes = (lambda: [1, 2], lambda: q("list_of", [1, 2]), lambda: (1, 2), lambda: L([1]), lambda: {1, 2},
         lambda: {1: 2}, lambda: bytearray(b"ab"), lambda: frozenset((1, 2)), lambda: "ab", lambda: 5,
         lambda: D({1: 2}))
for make in makes:
    for b in [3], (3,), "xy", 2, -1, {2, 3}, {2: 3}, b"c", range(2), 1.5, None:
        for f, op in ("add_in", "+"), ("mul_in", "*"), ("or_in", "|"), ("and_in", "&"), ("sub_in", "-"), \
                ("xor_in", "^"):
            got, wanted = in_place(f, make, b), as_python(op, make, b)
            assert got[2:] == wanted[2:] or type(wanted[1]) in (int, str), (make(), op, b, got, wanted)
            assert got[:2] == wanted[:2] or got[0] == wanted[0] == "TypeError", (make(), op, b, got, wanted)
            if type(got[3]) is list:
                agree(got[3], wanted[3])
class B(bytearray): pass
for a, f, b in ((L([1]), "__iadd__", (2,)), (L([1]), "__imul__", 2), (D(a=1), "__ior__", {2: 3}),
                (D(a=1), "__ior__", [(2, 3)]), (B(b"a"), "__iadd__", b"b"), (B(b"a"), "__imul__", 2)):
    assert getattr(a, f)(b) is a and getattr(type(a), f)(a, b) is a and getattr(type(a).__base__, f)(a, b) is a
assert tried(list.__iadd__, (1,), [2])[0] == "TypeError"
assert q("add_in", In(), 1) == ("iadd", 1) and q("concat", [1], [2]) == [1, 2]
assert q("add_in", [1], Right()) == ("radd", [1])
for b in (3,), "xy", range(2), {5: 6}:
    l = [1]
    assert q("concat_in", l, b) is l
    agree(l, [1, *b])
l = [1, 2]
assert q("repeat_in", l, 3) is l
agree(l, [1, 2] * 3)
b = bytearray(b"ab")
assert q("concat_in", b, b"c") is b and b == b"abc" and q("repeat_in", b, 2) is b and b == b"abcabc"
assert q("concat_in", (1,), (2,)) == (1, 2) and q("repeat_in", (1,), 2) == (1, 1)
assert tried(q, "concat_in", [1], 5)[0] == "TypeError" and tried(q, "concat_in", 1, 5)[0] == "TypeError"

# Classes over `dict`.
d = D(a=1, b=[2])
assert q("get", d, "a") == 1 and q("get", d, "b") is d["b"] and q("in", d, "a") == 1 and q("in", d, "z") == 0
assert tried(q, "get", d, "z") == ("KeyError", "'z'") and tried(q, "get", d, [])[0] == "TypeError"
assert q("set", d, "c", inner) == 0 and d["c"] is inner and q("get", d, "c") is inner
assert q("get", Miss(a=1), "a") == 1 and q("get", Miss(a=1), "b") == ("missed", "b")
o = Own(a=1)
assert q("get", o, "a") == ("own", "a") and q("in", o, "zz") == 1
q("set", o, "k", 5)
assert dict.__getitem__(o, "k") == ("set", 5)
D.__getitem__ = lambda self, key: "later"
D.__contains__ = lambda self, key: True
D.__setitem__ = lambda self, key, value: None
assert q("get", d, "a") == "later" and q("in", d, "z") == 1 and q("set", d, "n", 1) == 0 and len(d) == 3
keep.clear()
gc.collect()
"#;

const FUNCTIONS_THAT_WHEELS_CALL: &str = r#"
import errno, gc, io, os, sys, threading

def check(got, wanted):
    assert got == wanted, (got, wanted)

def raises(kinds, f, *args):
    try:
        got = f(*args)
    except kinds:
        return
    raise AssertionError((args, got))

# The names of 3.12's headers for the functions that parse and build.
check(m.old('parse', (4, 'hello')), (9, 'hello'))
check(m.old('parse', (4, b'by')), (6, 'by'))
raises(TypeError, m.old, 'parse', ('x', 'y'))
check(m.old('keywords', (1,), {'second': 7}), 107)
check(m.old('keywords', (2,), {}), 205)
raises(TypeError, m.old, 'keywords', (1,), {'third': 7})
check(m.old('call', lambda *a: a), (3, 'ab'))
check(m.old('method', 'banana'), 'bxynxynxy')

# Buffers.
check(m.old('read', b'bytes'), b'bytes')
check(m.old('read', bytearray(b'array')), b'array')
check(m.old('write', bytearray(3)), bytearray(b'www'))
raises((TypeError, BufferError), m.old, 'write', b'const')
raises(TypeError, m.old, 'read', 7)
check([m.old('readable', x) for x in (b'', bytearray(), memoryview(b'a'), 'a', 1, None)],
      [True, True, True, False, False, False])

# errno: the class, its fields, and the names.
def fails(*args):
    try:
        m.old(*args)
    except Exception as e:
        return type(e).__name__, e.args, getattr(e, 'errno', 0), \
            getattr(e, 'filename', 0), getattr(e, 'filename2', 0)
text = os.strerror(errno.ENOENT)
check(fails('errno', OSError, errno.ENOENT),
      ('FileNotFoundError', (errno.ENOENT, text), errno.ENOENT, None, None))
check(fails('errno', OSError, errno.EACCES),
      ('PermissionError', (errno.EACCES, os.strerror(errno.EACCES)), errno.EACCES, None, None))
check(fails('errno', ValueError, errno.ENOENT), ('ValueError', (errno.ENOENT, text), 0, 0, 0))
check(fails('errno_name', OSError),
      ('FileNotFoundError', (errno.ENOENT, text), errno.ENOENT, 'some.txt', None))
check(fails('errno_object', OSError, b'raw'),
      ('FileNotFoundError', (errno.ENOENT, text), errno.ENOENT, b'raw', None))
check(fails('errno', OSError, errno.ENOENT, 'both'),
      ('FileNotFoundError', (errno.ENOENT, text), errno.ENOENT, 'both', 'both'))

# Files.
out = io.StringIO()
m.old('file', out, "it's")
check(out.getvalue(), '"it\'s" and it\'s')
raises(AttributeError, m.old, 'file', 1, 2)
lines = io.StringIO('one\ntwo\nthree')
check([m.old('line', lines, n) for n in (0, -1, 2, -1)], ['one\n', 'two', 'th', 'ree'])
raises(EOFError, m.old, 'line', lines, -1)
check(m.old('line', lines, 0), '')
check(m.old('line', io.BytesIO(b'raw\n'), -1), b'raw')

# A C function's parts.
check(m.old('cfunction', m.old), (True, 1, m))
check(m.old('cfunction', m.held), (False, 4, m))
raises(SystemError, m.old, 'cfunction', 5)

# The interpreter, the collector, and the rest.
check(m.old('interpreter'), True)
check(gc.isenabled(), True)
check(m.old('collector'), (1, 0, 0, 1))
gc.disable()
check(m.old('collector'), (0, 0, 0, 1))
check(gc.isenabled(), True)
check(m.old('partition', 'a.b.c', '.'), (('a', '.', 'b.c'), ('a.b', '.', 'c')))
def f(): pass
check(m.old('code', f.__code__), f.__code__.co_code)
m.old('sys', 'of_the_test', [1])
check(sys.of_the_test, [1])
m.old('sys', 'of_the_test')
check(hasattr(sys, 'of_the_test'), False)
m.old('sys', 'of_the_test')
for t in ('', 'plain', 'caf\xe9', '\u4e2d\u6587', '\U0001f600!', '\ud800'):
    check(m.old('wide', t), (t, t))
check(m.old('wide', 'nu\0ll'), ('nu\0ll', 'nu'))

# C's locks keep threads apart that don't have the GIL.
before = m.count(0, 0)
for kind in (0, 1):
    threads = [threading.Thread(target=m.count, args=(kind, 3000)) for _ in range(4)]
    for t in threads: t.start()
    for t in threads: t.join()
    check(m.count(kind, 0), before + 12000)
    before += 12000

# What isn't a function in a type's struct, asked for by its slot's number.
class Under(m.Full):
    __slots__ = ()
class Plain:
    pass
for cls in (m.Full, Under, Plain, object, type, int, dict, list, ValueError, type(m), m.Row):
    assert m.api("own_slots", cls), cls
    assert m.api("up", cls) in [c.__name__ for c in cls.__mro__], cls
up = m.api("spec_type", m.Full)
assert m.api("up", up) == "Plain" and m.api("own_slots", up)

def some():
    yield 1
    yield "b"
def fails():
    yield 1
    raise ValueError("no more")
class Steps:
    n = 0
    def __iter__(self):
        return self
    def __next__(self):
        self.n += 1
        if self.n > 3:
            raise StopIteration
        return self.n
for make, items in (
    (lambda: iter([1, 2]), [1, 2]), (some, [1, "b"]), (Steps, [1, 2, 3]),
    (lambda: iter(()), []), (lambda: map(str, (1, 2)), ["1", "2"]),
    (lambda: iter({"a": 1}.items()), [("a", 1)]), (lambda: iter(m.Full(4)), [4, 5]),
):
    assert m.api("next_items", make()) == items
for what, make, text in (
    (ValueError, fails, "no more"),
    (TypeError, lambda: [1], "expected an iterator, got 'list'"),
    (TypeError, lambda: 5, "expected an iterator, got 'int'"),
):
    try:
        m.api("next_items", make())
    except what as e:
        assert str(e) == text
    else:
        raise AssertionError(text)

big = sys.maxsize
class Text(str):
    pass
texts = "abcabc", "", "a", "h\u00e9llo \u4e16\u754c \U0001f600", "x\ud800y", Text("abc")
parts = "", "abc", "a", "c", "h\u00e9", "\U0001f600", "\u4e16\u754c \U0001f600", "\ud800y", "llo", "x", "abcabcd"
for text in texts:
    for part in parts:
        for at in (0, big), (1, big), (0, 3), (-3, big), (2, 1), (0, -1), (9, big), (1, 4), (3, 3), (-99, 99):
            assert m.api("tail", (text, part), at, -1) == str(text).startswith(part, *at), (text, part, at)
            assert m.api("tail", (text, part), at, 1) == str(text).endswith(part, *at), (text, part, at)
for pair in (("a", 1), (b"a", "a"), (None, "a")):
    try:
        m.api("tail", pair, (0, 1), 1)
    except TypeError as e:
        assert str(e).startswith("must be str, not ")
    else:
        raise AssertionError(pair)

for n in 0, 1, 127, 128, 255, 256, -1, -128, -129, 2**63, -2**63, 2**64 - 1, 2**70, -2**70:
    for size in 0, 1, 2, 8, 9, 16:
        for little in 0, 1:
            for signed in 0, 1:
                order = "little" if little else "big"
                try:
                    want, text = n.to_bytes(size, order, signed=bool(signed)), None
                except OverflowError as e:
                    want, text = None, str(e)
                how = little, signed
                done, got = m.api("to_bytes", n, size, how + (0,))
                assert (done, got) == (0, want) if want is not None else done == -1, (n, size, how)
                try:
                    assert m.api("to_bytes", n, size, how + (1,)) == (0, want)
                except OverflowError as e:
                    assert str(e) == text, (str(e), text)
assert m.api("strides", 8, ord("C")) == (120, 40, 8)
assert m.api("strides", 8, ord("F")) == (8, 16, 48)
assert m.api("clear", {1: 2}) == {}
items = [1]
assert m.api("extend_inside", items, (2, 3)) is None and items == [1, 2, 3]
try:
    m.api("extend_inside", items, 5)
except TypeError as e:
    assert str(e) == "'int' object is not iterable"
else:
    raise AssertionError(items)
"#;

/// What only C has is C's alone, with no copy to compare; asked for again it
/// is the list it was.
const LISTS_THAT_ONLY_C_HAS: &str = "
import gc
class Item:
    pass
def idle(n=200):
    for _ in range(n):
        m.truth(1)
for n in (0, 1, 3, 40, 70000):
    first = Item()
    items = [first, 1.5, 'text', None, (1, 2), [3], 2**70, b'b', True, {4: 5}]
    items = (items * (n // 10 + 1))[:n]
    l = list(items)
    known = id(l)
    m.hold(l)
    idle()
    del l
    idle()
    # C writes, by the macros and by functions, with no list of the VM's.
    if n:
        m.poke(n - 1, 'last')
        items[-1] = 'last'
    for v in ('a', first, [6]):
        items.append(v)
        assert m.grow(v) == len(items)
        idle(70)
    assert m.peek() == tuple(items)
    l = m.held()
    assert l == items and id(l) == known and l[-2] is first
    assert m.held() is l
    # Both have it again.
    l.append('vm')
    assert m.peek()[-1] == 'vm'
    m.grow('c')
    assert l[-2:] == ['vm', 'c'] and len(l) == len(items) + 2
    idle()
    assert m.peek() == tuple(l)
    # Lists in it are the same lists, also when only it has them.
    inner = l[-3]
    inner.append(7)
    again = id(inner)
    del l, inner
    idle(700)
    l = m.held()
    assert l[-3] == [6, 7] and id(l[-3]) == again
    del l, items, first
    idle()
    gc.collect()
    assert len(m.held()) == n + 5
    idle(300)
    m.start()

# Let go of while it is C's alone, or handed over with the last reference.
for _ in range(50):
    l = m.start()
    for i in range(20):
        m.grow([i])
    del l
    idle(130)
    if _ % 2:
        l = m.held()
        m.start()
        assert l == [[i] for i in range(20)]

# One that holds itself.
l = m.start()
l.append(l)
del l
idle(300)
l = m.held()
assert l[0] is l
l.clear()
m.start()
";

/// The attributes of classes, which the bridge remembers the places of: every
/// change to one shows at once.
const ATTRIBUTES_OF_CLASSES: &str = r#"
import enum, gc, weakref

api = m.api

class Color(enum.Enum):
    RED = 1
    GREEN = 2

class Meta(type): pass
class Base(metaclass=Meta):
    first = "base"
    shared = [1]
class Kid(Base):
    own = 5
class Thing: pass
thing = Thing()
Kid.thing = thing

def get(c, name):
    for _ in range(3):
        a = api("getattr", c, name)
        b = api("getattrs", c, name)
        assert a is b or a == b, (c, name, a, b)
    return a

def missing(c, name):
    for _ in range(3):
        try:
            api("getattr", c, name)
        except AttributeError as e:
            assert e.name == name and e.obj is c
        else:
            raise AssertionError((c, name))

for _ in range(20):
    assert get(Color, "RED") is Color.RED and get(Color, "GREEN") is Color.GREEN
    assert get(Color, "RED").value == 1
    assert get(Kid, "first") == "base" and get(Kid, "own") == 5
    assert get(Kid, "shared") is Base.shared and get(Kid, "thing") is thing
missing(Color, "BLUE")
missing(Kid, "none")

# The value replaced, on the class and a base, by one of its kind and not.
for v in 6, 7, "text", None, 2.5, [2], thing, Color.RED, 8:
    Kid.own = v
    assert get(Kid, "own") is v
    Base.first = v
    assert get(Kid, "first") is v and get(Base, "first") is v
Kid.first = "kid"
assert get(Kid, "first") == "kid" and get(Base, "first") == 8
del Kid.first
assert get(Kid, "first") == 8
del Kid.own
missing(Kid, "own")
Kid.own = 1
assert get(Kid, "own") == 1

# Functions, methods, and what else a read binds.
Kid.own = lambda self=None: 3
assert get(Kid, "own")() == 3
Kid.own = classmethod(lambda c: c)
assert get(Kid, "own")() is Kid and get(Kid, "own").__self__ is Kid
Kid.own = staticmethod(lambda: 4)
assert get(Kid, "own")() == 4
Kid.own = property(lambda self: 5)
assert get(Kid, "own") is Kid.__dict__["own"]

# The value's class comes to be a descriptor's, and no more.
assert get(Kid, "thing") is thing
Thing.__get__ = lambda self, o, c: ("got", c)
assert get(Kid, "thing") == ("got", Kid)
del Thing.__get__
assert get(Kid, "thing") is thing
class Other:
    def __get__(self, o, c): return "other"
thing.__class__ = Other
assert get(Kid, "thing") == "other"
thing.__class__ = Thing
assert get(Kid, "thing") is thing

# The metaclass has the name first.
Meta.first = "plain"
assert get(Kid, "first") == 8
Meta.first = property(lambda c: "of the metaclass")
assert get(Kid, "first") == "of the metaclass" == get(Base, "first")
del Meta.first
assert get(Kid, "first") == 8
Meta.__getattribute__ = lambda c, name: "all"
assert get(Kid, "first") == "all" == get(Kid, "none")
del Meta.__getattribute__
assert get(Kid, "first") == 8
Meta.__getattr__ = lambda c, name: "else"
assert get(Kid, "none") == "else" and get(Kid, "first") == 8
del Meta.__getattr__
missing(Kid, "none")

# The bases change.
class Before:
    first = "before"
class After(Before): pass
class Instead:
    first = "instead"
assert get(After, "first") == "before"
After.__bases__ = (Instead,)
assert get(After, "first") == "instead"

# Nothing is kept that the class let go of.
gone = []
class Dies:
    def __del__(self): gone.append(get(Kid, "dies"))
Kid.dies = Dies()
ref = weakref.ref(get(Kid, "dies"))
Kid.dies = 1
gc.collect()
assert ref() is None and gone == [1], gone

# Many names and classes, more than there are places.
many = [type("C%d" % i, (Base,), {"n%d" % k: (i, k) for k in range(20)}) for i in range(40)]
for _ in range(3):
    for i, c in enumerate(many):
        for k in range(20):
            assert api("getattr", c, "n%d" % k) == (i, k)
        c.n3 = (i, 3)
# Super objects, one of which lacks what the other has.
class Full:
    kind = 'full'
    def greet(self): return 'hello'
class Fuller(Full):
    kind = 'fuller'
class Empty: pass
class Emptier(Empty): pass
full, empty = Fuller(), Emptier()
for i in range(20):
    for how in 'getattr', 'getattrs':
        assert api(how, super(Fuller, full), 'greet')() == 'hello'
        assert api(how, super(Fuller, full), 'kind') == 'full'
        for name in 'greet', 'kind':
            try:
                raise SystemExit(api(how, super(Emptier, empty), name))
            except AttributeError as e:
                assert str(e) == "'super' object has no attribute '%s'" % name, e
"#;

/// What C reads of an extension's objects, whose getters and fields the
/// bridge remembers by the type: every change to a class shows at once.
const ATTRIBUTES_OF_OBJECTS: &str = r#"
import gc, sys, weakref

api = m.api

def get(o, name, of='getattr getattrs generic'):
    out = []
    for _ in range(3):
        for how in of.split():
            out.append(api(how, o, name))
    assert all(same(a, out[0]) for a in out), (o, name, out)
    return out[0]

def same(a, b): return a is b or a == b or type(a) is type(b) is m.Num

def fails(o, name, kind=AttributeError, of='getattr getattrs generic'):
    said = []
    for _ in range(3):
        for how in of.split():
            try:
                raise SystemExit((how, api(how, o, name)))
            except kind as e:
                said.append(str(e))
    assert len(set(said)) == 1, said
    return said[0]

row, empty = m.Row(2), m.Row(0)
for _ in range(5):
    assert get(row, 'shape') == (2, None) and get(empty, 'shape') == (0, None)
    assert get(row, 'kind') is get(empty, 'kind')
    assert get(row, 'first').item() == 0.0
    assert fails(empty, 'first') == 'empty'
assert "no attribute 'none'" in fails(row, 'none')

# (Fields, one of them null.)
vat, kind = m.Vat(1), m.Kind(m.Num)
assert get(vat, 'inits') == vat.inits and get(vat, 'given') == vat.given
assert get(kind, 'type') is m.Num and get(kind, 'size') == kind.size
none = m.Kind()
assert "'type'" in fails(none, 'type') or none.type is None

# A subclass, which has a value of its own for the name, an override, and
# hooks, each of them for some time.
class Kid(m.Wide): pass
class Grandkid(Kid): pass
wide, kid, last = m.Wide(), Kid(), Grandkid()
for i, o in enumerate((wide, kid, last)):
    o.width = i + 3
def all_plain():
    for i, o in enumerate((wide, kid, last)):
        assert get(o, 'width') == i + 3 == get(o, 'fixed')
all_plain()
Kid.width = property(lambda self: 'property')
assert get(kid, 'width') == 'property' == get(last, 'width') and get(wide, 'width') == 3
del Kid.width
all_plain()
Kid.width = 'text'
assert get(kid, 'width') == 'text' == get(last, 'width')
last.__dict__['width'] = 'own'
assert get(last, 'width') == 'own' and get(kid, 'width') == 'text'
del Kid.width
all_plain()
del last.__dict__['width']
Grandkid.__getattribute__ = lambda self, name: 'hook'
assert get(last, 'width', 'getattr getattrs') == 'hook' and get(last, 'width', 'generic') == 5
assert get(kid, 'width') == 4
del Grandkid.__getattribute__
all_plain()
Kid.__getattr__ = lambda self, name: 'else ' + name
assert get(kid, 'none', 'getattr getattrs') == 'else none' and get(kid, 'width') == 4
assert "'none'" in fails(last, 'none', of='generic')
del Kid.__getattr__
all_plain()
fails(kid, 'none')
kid.none = 7
assert get(kid, 'none') == 7
fails(last, 'none')
class Other(m.Wide):
    width = 1
kid.__class__ = Other
assert get(kid, 'width') == 1 and get(kid, 'fixed') == 4
kid.__class__ = Kid
all_plain()
class Fails(m.Wide):
    @property
    def width(self): return 1 // 0
fails(Fails(), 'width', ZeroDivisionError)

# Many types and names, more than there are places.
many = [type('K%d' % i, (m.Wide,), {'n%d' % k: (i, k) for k in range(20)}) for i in range(40)]
made = [c() for c in many]
for i, o in enumerate(made):
    o.width = i
for _ in range(3):
    for i, o in enumerate(made):
        assert api('getattr', o, 'width') == i == api('getattr', o, 'fixed')
        for k in range(20):
            assert api('getattr', o, 'n%d' % k) == (i, k)

# Methods of classes that Python code made, as C asks for them: bound to the
# object, for as long as the class and the object are as they were.
def reads(o, name):
    out = []
    for _ in range(3):
        out += [api('getattr', o, name), api('getattrs', o, name)]
        has, has_text, (r, found), (r_text, found_text) = m.probe(o, name)
        assert has == has_text == r == r_text == 1
        out += [found, found_text]
    assert all(v == out[0] and type(v) is type(out[0]) for v in out), out
    return out[0]
def lacks(o, name):
    for _ in range(3):
        assert m.probe(o, name) == [0, 0, 0, 0] or m.probe(o, name)[:2] == [0, 0]
        fails(o, name, of='getattr getattrs')
class Plain:
    def hello(self, *args): return self.n, args
    @staticmethod
    def alone(*args): return args
    @classmethod
    def ours(cls): return cls
    def __init__(self, n): self.n = n
class Derived(Plain): pass
class Text(str):
    def hello(self): return self + '!'
class Slotted:
    __slots__ = 'n', '__weakref__'
    hello, __init__ = Plain.hello, Plain.__init__
one, two, text, small = Plain(1), Derived(2), Text('three'), Slotted(4)
for o, n in (one, 1), (two, 2), (small, 4):
    bound = reads(o, 'hello')
    assert bound.__self__ is o and bound.__func__ is Plain.hello
    assert bound('x') == (n, ('x',)) and reads(o, 'n') == n
assert reads(text, 'hello')() == 'three!' and reads(text, 'upper')() == 'THREE'
assert reads(two, 'alone')(5) == (5,) and reads(two, 'ours')() is Derived
lacks(one, 'none'); lacks(two, 'none'); lacks(small, 'none')
two.hello = 'own'
assert reads(two, 'hello') == 'own' and reads(one, 'hello')() == (1, ())
del two.hello
assert reads(two, 'hello')() == (2, ())
two.__dict__['hello'] = 'own too'
assert reads(two, 'hello') == 'own too'
two.__dict__.clear(); two.n = 2
def other(self): return 'other', self.n
Derived.hello = other
assert reads(two, 'hello')() == ('other', 2) and reads(one, 'hello')() == (1, ())
Derived.hello = property(other)
assert reads(two, 'hello') == ('other', 2)
del Derived.hello
assert reads(two, 'hello')() == (2, ())
Plain.hello = other
assert reads(two, 'hello')() == ('other', 2) and reads(one, 'hello')() == ('other', 1)
del Plain.hello
lacks(one, 'hello'); lacks(two, 'hello')
Plain.hello = other
Derived.__getattribute__ = lambda self, name: 'hook ' + name
assert reads(two, 'hello') == 'hook hello' and reads(one, 'hello')() == ('other', 1)
del Derived.__getattribute__
Derived.__getattr__ = lambda self, name: 'else ' + name
assert reads(two, 'hello')() == ('other', 2) and reads(two, 'none') == 'else none'
class Later:
    def hello(self): return 'later'
two.__class__ = Later
assert reads(two, 'hello')() == 'later'
# (Neither the object nor the class's function stays behind.)
seen = weakref.ref(one), weakref.ref(small)
counts = sys.getrefcount(other)
for _ in range(100):
    api('getattr', one, 'hello'); m.probe(one, 'hello')
assert abs(sys.getrefcount(other) - counts) <= 1, (sys.getrefcount(other), counts)
del one, small, bound, o
gc.collect()
assert [r() for r in seen] == [None, None]
f = weakref.ref(other)
del other, Plain.hello
gc.collect()
assert f() is None

# Slices, whose parts are integers, or say that they are.
class Index:
    def __init__(self, n): self.n = n
    def __index__(self):
        if isinstance(self.n, int): return self.n
        raise self.n
big = sys.maxsize
for parts, first in [
    ((None, None, None), (0, big, 1)),
    ((1, 5, 2), (1, 5, 2)),
    ((None, None, -1), (big, -big - 1, -1)),
    ((True, 1 << 80, 1 << 80), (1, big, big)),
    ((-1 << 80, 3, -1 << 80), (-big - 1, 3, -big)),
    ((Index(2), Index(7), Index(3)), (2, 7, 3)),
    ((Index(-1 << 70), Index(1 << 70), None), (-big - 1, big, 1)),
]:
    for _ in range(3):
        assert api('unpack', slice(*parts)) == first * 2, (parts, api('unpack', slice(*parts)))
for parts, kind, text in [
    ((1, 2, 0), ValueError, 'slice step cannot be zero'),
    (('a', 2, 1), TypeError, 'slice indices must be integers or None or have an __index__ method'),
    ((1, 2.5, 1), TypeError, 'slice indices must be integers or None or have an __index__ method'),
    ((1, Index(KeyError('mine')), 1), KeyError, "'mine'"),
    ((Index(OSError('it')), 2, 1), OSError, 'it'),
]:
    for _ in range(3):
        try:
            raise SystemExit(api('unpack', slice(*parts)))
        except kind as e:
            assert str(e) == text, (parts, e)

# A slice that C has is what it was for as long as it's kept, and its parts
# go with it.
class Part(Index): pass
kept, refs = [], []
for i in range(100):
    part = Part(i)
    refs.append(weakref.ref(part))
    s = slice(part, i, [i])
    api('getattr', s, 'stop')
    if i % 7 == 0:
        kept.append(s)
        api('getattr', s, 'start')
    del part, s
gc.collect()
assert [r() is not None for r in refs] == [i % 7 == 0 for i in range(100)]
for i, s in zip(range(0, 100, 7), kept):
    assert get(s, 'start', 'getattr') is refs[i]() and get(s, 'stop', 'getattr') == i
    assert get(s, 'step', 'getattr') == [i]
kept.clear(); del s
gc.collect()
assert not any(r() for r in refs)

# Sequences of the extension's, which C goes through: to the first
# IndexError, or a StopIteration, and no further.
hows = 'fast', 'fast_list', 'fast_tuple'
for _ in range(3):
    for how in hows:
        assert [x.item() for x in api(how, row)] == [0.0, 1.0] and list(api(how, empty)) == []
        assert type(api(how, row)) is (tuple if how == 'fast_tuple' else list)
class ByIndex:
    def __init__(self, end): self.end = end
    def __getitem__(self, i):
        if i < 3: return [i]
        raise self.end
class Rows(m.Table): pass
for how in hows:
    for end in IndexError(), StopIteration():
        assert list(api(how, ByIndex(end))) == [[0], [1], [2]]
    try:
        raise SystemExit(api(how, ByIndex(KeyError('end'))))
    except KeyError:
        pass
    try:
        raise SystemExit(api(how, m.Row(20)))
    except ValueError as e:
        assert str(e) == 'unlucky'
    for n in 1, None:
        try:
            raise SystemExit(api(how, n))
        except TypeError as e:
            assert str(e) == ('no sequence' if how == 'fast' else
                              "'%s' object is not iterable" % type(n).__name__), e
"#;

/// Types whose instances export their memory say so in their structs, and
/// whether they want to hear when it's no longer used.
const BUFFERS_BY_THE_TYPE: &str = r"
import array, gc, mmap, sys

api = m.api

class Mine(bytearray): pass
class Map(mmap.mmap): pass
class Text(bytes): pass
class Only:
    def __init__(self): self.b = bytearray(b'12345678')
    def __buffer__(self, flags): return memoryview(self.b)
class Both(Only):
    gone = 0
    def __release_buffer__(self, view):
        self.gone += 1
        view.release()
def mapped(kind):
    made = kind(-1, 8)
    made[:] = b'12345678'
    return made

data = b'12345678'
for _ in range(3):
    for o, viewed in [
        (bytearray(data), True), (Mine(data), True), (array.array('b', data), True),
        (mapped(mmap.mmap), True), (mapped(Map), True), (memoryview(data), True),
        (data, False), (Text(data), False), (Only(), False), (Both(), True),
    ]:
        before = sys.getrefcount(o)
        held = api('holder', o)
        assert (type(held) is memoryview and held is not o) is viewed, o
        assert held is o or viewed
        assert bytes(held) == data == bytes(memoryview(o)) == b''.join([memoryview(o)])
        if not isinstance(o, Only):
            assert api('by_slot', o) == data, type(o)
        del held
        assert sys.getrefcount(o) == before, type(o)
    for o in 5, 'text', [1], object(), None:
        assert api('holder', o) == 'no buffer'
both = Both()
api('holder', both)
assert both.gone == 1, both.gone

# What is held can't be resized or closed.
for o, change in [
    (bytearray(data), lambda o: o.extend(b'more')),
    (Mine(data), lambda o: o.append(1)),
    (array.array('b', data), lambda o: o.append(1)),
    (mapped(mmap.mmap), lambda o: o.close()),
    (mapped(Map), lambda o: o.close()),
]:
    held = api('holder', o)
    try:
        change(o)
    except BufferError:
        pass
    else:
        raise AssertionError(type(o))
    assert bytes(held) == data
    del held
    gc.collect()
    change(o)

# Subclasses of a mapping.
mine = mapped(Map)
assert bytes(mine) == data and bytearray(mine) == data and b''.join([mine, mine]) == data * 2
view = memoryview(mine)
assert view.obj is mine and view[0] == 49
view[0] = 50
assert mine[0] == 50
view.release()
mine.close()

for t, gives in [(bytes, False), (bytearray, True), (memoryview, True), (mmap.mmap, True)]:
    assert hasattr(t, '__buffer__') and hasattr(t, '__release_buffer__') is gives, t
";

/// The calls that the bridge answers without telling the VM of a change of
/// sides where they run none of the program's code: they give what they give
/// where they do.
const ANSWERS_WITHOUT_A_DETOUR: &str = r#"
import gc, sys, weakref
api = m.api

# What is out of range is an `IndexError`.
xs, t = [1, 'b', None], (1, 'b', None)
for i in range(3):
    assert api('list_at', xs, i) == api('tuple_at', t, i) == api('list_ref', xs, i) == xs[i]
for i in -1, 3, 10 ** 9:
    assert raised(api, 'list_at', xs, i) == ('IndexError', 'list index out of range'), i
    assert raised(api, 'list_ref', xs, i) == ('IndexError', 'list index out of range'), i
    assert raised(api, 'tuple_at', t, i) == ('IndexError', 'tuple index out of range'), i
    assert raised(api, 'list_put', xs, i, 0) == ('IndexError', 'list assignment index out of range'), i
for s in 'abc', '\xe9\u20ac\U0001f600':
    assert [api('char_at', s, i) for i in range(3)] == [ord(c) for c in s]
    for i in -1, 3, 10 ** 9:
        assert raised(api, 'char_at', s, i) == ('IndexError', 'string index out of range'), i
assert raised(api, 'char_at', b'abc', 0)[0] == 'TypeError'

# The constants, and what is equal to them.
class Falsy:
    def __bool__(self): return False
class Odd:
    def __bool__(self): raise ValueError('odd')
for v in None, True, False, 0, 1, 1.0, '', 'a', (), (0,), Falsy(), Num(0.0):
    assert m.truth(v) == bool(v), v
assert raised(m.truth, Odd()) == ('ValueError', 'odd')
for v in None, True, False, 0, 1, (None, True), (False, (None, 1.5)), ('a', None):
    assert api('hash', v) == hash(v), v
for v in (True, 1, 1.0), (False, 0, 0.0):
    assert len({api('hash', x) for x in v}) == 1

# Tuples of plain values, in tuples, and with others among them.
class Loud:
    def __init__(self, v): self.v = v
    def __eq__(self, o): log.append(self.v); return isinstance(o, Loud) and self.v == o.v
    def __lt__(self, o): log.append(-self.v); return self.v < o.v
    __hash__ = None
nan = float('nan')
values = [
    (), (1,), (1.0,), ('1',), (1, 2), (1, 2.5), (1, 'a'), ('a', 1), ((1, 2), 3), ((1, 'b'), 3),
    (None,), (True,), (nan,), (nan, 1), (2 ** 70,), (2 ** 70, 1), ((((((1,),),),),),), ((((((2,),),),),),),
    ([1],), (b'1',), [1], [1, 2], 1, '1', 'b',
]
for a in values:
    for b in values:
        for k, op in enumerate(('<', '<=', '==', '!=', '>', '>=')):
            want = raised(eval, f'a {op} b', {'a': a, 'b': b})
            if want is None:
                got = eval(f'a {op} b', {'a': a, 'b': b})
                assert api('compare', k, a, b) is got, (a, op, b)
            else:
                assert raised(api, 'compare', k, a, b) == want, (a, op, b)
        for k in 2, 3:
            assert api('compare_bool', k, a, b) == (a == b or a is b) ^ (k == 3), (a, b, k)
log = []
assert api('compare', 0, (1, Loud(1), Loud(2), Loud(5)), (1, Loud(1), Loud(3), Loud(4))) is True
assert log == [1, 2, -2], log

# An attribute that is the object's own, after what comes before it.
class Point:
    kind = 'point'
    def __init__(self, x, y): self.x, self.y = x, y
    def area(self): return self.x * self.y
class Asked(Point):
    def __getattr__(self, name): return 'asked', name
class First(Point):
    def __getattribute__(self, name): return 'first', name
get = lambda o, name: api('getattr', o, name)
text = 'some text that is long enough'
for cls in Point, Asked:
    for i in range(40):
        p = cls(i, text)
        other = cls([i], p)
        assert get(p, 'x') == i and get(p, 'y') is text and get(other, 'y') is p
        assert get(other, 'x') is other.x and get(p, 'kind') == 'point'
        assert get(cls(3, 4), 'area')() == 12
        if i % 3 == 0:
            p.kind = i
            assert get(p, 'kind') == i
        if i % 4 == 0:
            del p.x
            if cls is Point:
                assert raised(get, p, 'x')[0] == 'AttributeError'
            else:
                assert get(p, 'x') == ('asked', 'x')
            p.z, p.x = 1, 2
            assert (get(p, 'x'), get(p, 'z'), get(p, 'y')) == (2, 1, text)
        if i % 5 == 0:
            p.__dict__ = {'y': 7}
            assert get(p, 'y') == 7
            p.__dict__['x'] = 8
            assert get(p, 'x') == 8
assert get(First(1, 2), 'x') == ('first', 'x')
p = Point(1, 2)
assert get(p, 'x') == 1
Point.x = property(lambda self: 'property')
assert get(p, 'x') == 'property'
del Point.x
assert get(p, 'x') == 1
Point.y = 5
assert get(p, 'y') == 2 and get(Point, 'y') == 5
del Point.y
assert raised(get, p, 'gone') == ('AttributeError', "'Point' object has no attribute 'gone'")

# A function that is read from a module again and again, and replaced.
import builtins, types
mod = types.ModuleType('mod')
for i in range(300):
    assert get(builtins, 'len') is len and get(builtins, 'next') is next
    mod.f = (len, min, max)[i % 3]
    assert get(mod, 'f') is mod.f
mod = None

# Sets and tuples that go take what only they have along, at once.
class Item:
    pass
gone = []
def fresh():
    it = Item()
    weakref.finalize(it, gone.append, 1)
    return it
def one():
    yield fresh()
    yield 'text'
counts = []
for i in range(20):
    api('steps', list(range(5)), lambda: counts.append(len(gone)))
    for how in 'set_new', 'frozen_new', 'tuple':
        before = len(gone)
        api(how, one())
        assert len(gone) == before + 1, (how, len(gone), before)
seen = []
def step():
    it = Item()
    seen.append(weakref.ref(it, lambda r: seen.append('dead')))
    yield it
s = api('set_new', step())
assert len(seen) == 1
r = weakref.ref(s)
del s
assert r() is None and seen[1:] == ['dead'], seen
f = api('frozen_new', (1, 2, 3))
r = weakref.ref(f)
assert r() == {1, 2, 3}
del f
assert r() is None

# What an iterator gives goes to the end of a list as it comes.
def three(then=None):
    yield 1
    yield [2]
    if then: raise then
    yield 'three'
for start in [], [0], list(range(100)):
    xs = list(start)
    m.seq('list_extend', xs, three())
    assert xs == start + [1, [2], 'three']
    xs = list(start)
    assert raised(m.seq, 'list_extend', xs, three(ValueError('stop'))) == ('ValueError', 'stop')
    assert xs == start + [1, [2]], xs
    m.seq('list_extend', xs, map(str, range(3)))
    m.seq('list_extend', xs, {'k': 1})
    m.seq('list_extend', xs, 'ab')
    assert xs[len(start):] == [1, [2], '0', '1', '2', 'k', 'a', 'b']
assert raised(m.seq, 'list_extend', [], 5) == ('TypeError', "'int' object is not iterable")
xs = [1, 2, 3]
def longer():
    for i in range(3):
        xs.append(i)
        yield 'y', i, len(xs)
m.seq('list_extend', xs, longer())
assert xs == [1, 2, 3, 0, ('y', 0, 4), 1, ('y', 1, 6), 2, ('y', 2, 8)], xs
inner = [5]
xs = [inner]
m.seq('list_extend', xs, (inner for _ in range(3)))
inner.append(6)
assert xs == [[5, 6]] * 4 and all(x is inner for x in xs)

# Members of a set, strings and numbers among them, added and asked for.
s = set()
for i in range(200):
    for k in i, str(i), i + 0.5, (i, 'a'), -i:
        new = k not in s
        assert api('set_has', s, k) == (not new)
        api('set_add', s, k)
        assert api('set_has', s, k) == 1 and k in s
n = len(s)
assert n == len(set(s)) == 999 and api('size', s) == n
for k in 5, 5.0, '5', True, (5, 'a'):
    api('set_add', s, k)
assert len(s) == n
class Str(str): pass
assert api('set_has', s, Str('7')) == 1 and api('set_has', s, Str('x')) == 0
api('set_add', s, Str('x'))
assert api('set_has', s, 'x') == 1 and len(s) == n + 1
assert raised(api, 'set_add', s, []) == raised(s.add, [])
f = frozenset([9])
two = [f, f]
assert raised(api, 'set_add', f, 1)[0] == 'SystemError' and f == {9}

# Many lists at once, long ones among them, and more after they went.
for n in 3000, 10, 3000:
    many = [api('list', range(i % 90)) for i in range(n)]
    assert all(x == list(range(i % 90)) for i, x in enumerate(many))
    for x in many: api('append', x, 'end')
    assert all(x[-1] == 'end' and len(x) == i % 90 + 1 for i, x in enumerate(many))
    del many, x
"#;

const WHAT_RUNS_NO_CODE: &str = r#"
import enum, itertools

api = m.api
log = []

class Plain: pass
class Hashed:
    def __init__(self, n): self.n = n
    def __hash__(self): log.append("hash"); return hash(self.n)
    def __eq__(self, o): log.append("eq"); return self.n == getattr(o, "n", o)
class Color(enum.Enum):
    RED = 1
    BLUE = 2
class Name(str): pass
class Bad:
    def __hash__(self): raise OSError("no hash")
    def __eq__(self, o): raise OSError("no eq")

def fails(what, f, *a):
    try:
        r = f(*a)
    except Exception as e:
        got = type(e).__name__ + ": " + str(e)
        assert got.startswith(what), got
    else:
        raise AssertionError((f, a, r))

for turn in range(60):
    p, q = Plain(), Plain()
    # Sets of anything, and what they refuse.
    for new, kind in ("set_new", set), ("frozen_new", frozenset):
        for items in ([], [1, 2, 1], (p, q, p), "hello", {1: 2}, range(5), {p, 1}, [Color.RED, "a", Name("a")],
                      frozenset([(1, 2), None]), iter([3, 4]), (x for x in "ab")):
            again = kind(items) if not hasattr(items, "__next__") else None
            r = api(new, items)
            assert type(r) is kind and (again is None or r == again), (r, items)
        fails("TypeError", api, new, [1, []])
        fails("TypeError", api, new, 5)
        fails("OSError: no hash", api, new, [Bad()])
        fails("ZeroDivisionError", api, new, (1 // x for x in (1, 0)))
    f = frozenset([1, p])
    assert api("frozen_new", f) is not f and api("frozen_new", f) == f
    s = {1, p}
    assert api("set_new", s) is not s and api("set_new", s) == s

    # Keys of every kind, in sets and dictionaries.
    s, d = set(), {}
    keys = [1, 1.5, True, "k", Name("n"), None, (1, "a"), (1, (p, 2)), p, Color.BLUE, frozenset([1, 2]), int, len, 10 ** 30, b"x"]
    for k in keys:
        assert api("set_has", s, k) == (k is True)
        api("set_add", s, k); api("set_add", s, k)
        api("dict_set", d, k, turn)
        assert api("set_has", s, k) == 1 and k in s and api("dict_getref", d, k) == (1, turn)
        assert api("hash", k) == hash(k)
    assert len(s) == len(d) == len(keys) - 1 and not api("set_has", s, q) and not api("set_has", s, Color.RED)
    assert api("set_has", s, Name("k")) and api("set_has", s, "n") and api("dict_getref", d, "n") == (1, turn)
    log.clear()
    h = Hashed(7)
    api("set_add", s, h)
    assert log[0] == "hash" and api("set_has", s, Hashed(7)) and api("set_has", s, 7) and log.count("eq") >= 1
    assert api("hash", (h, 1)) == hash((7, 1)) and api("hash", h) == hash(7)
    fails("TypeError", api, "set_add", s, [])
    fails("TypeError", api, "hash", ([],))
    fails("OSError: no hash", api, "hash", (1, Bad()))
    fails("TypeError", api, "dict_getref", d, {})

    # Membership.
    for box in [1, "a", p, None, 2.0, (1, 2), Color.RED], (1, "a", p, None, 2.0, (1, 2), Color.RED):
        for x in 1, "a", p, None, 2, (1, 2), Color.RED, 1.0, Name("a"):
            assert api("seq_has", box, x) == 1, x
        for x in 3, "b", q, (1,), Color.BLUE, []:
            assert api("seq_has", box, x) == 0, x
        assert api("seq_has", box, Hashed(2)) == 1
    assert api("seq_has", [Hashed(5)], 5) == 1 and api("seq_has", "hello", "ell") == 1
    fails("OSError: no eq", api, "seq_has", [1, 2], Bad())
    fails("TypeError", api, "seq_has", 5, 5)
    nan = float("nan")
    assert api("seq_has", [nan], nan) == 1 and api("seq_has", [float("nan")], nan) == 0

    # Iterators to their ends.
    l = [1, "b", p]
    for it, want in ((l, l), (reversed(l), l[::-1]), (iter({1: 2}), [1]), ({1: 2}.items(), [(1, 2)]), ({5}, [5]),
                     (enumerate("ab"), [(0, "a"), (1, "b")]), (zip(l, "xy"), [(1, "x"), ("b", "y")]),
                     (map(str, [1, 2]), ["1", "2"]), (range(3), [0, 1, 2]), (itertools.chain([1], (2,)), [1, 2]),
                     ((x for x in l if x), l), (b"ab", [97, 98])):
        assert api("all_of", it) == (want, None), (it, want)
    def grows(d):
        for k in d:
            d[k + 1] = 1
            yield k
    items, error = api("all_of", grows({1: 1}))
    assert items == [1] and type(error) is RuntimeError, (items, error)
    items, error = api("all_of", (1 // x for x in (1, 0)))
    assert items == [1] and type(error) is ZeroDivisionError
    fails("TypeError", api, "all_of", 5)

    # Built-in classes and the methods of texts.
    l = [3, 1, 2]
    r = api("vector", reversed, l)
    l.append(9)
    assert type(r) is type(reversed([])) and list(r) == [2, 1, 3], turn
    for f, *a in ((str, 5), (str, "a"), (str, [1, [p]]), (int, "12"), (int,), (float, "1.5"), (list, (1, 2)), (list, l), (tuple, l),
                  (set, l), (frozenset, "ab"), (dict, {1: 2}), (dict, [[1, 2]]), (bool, []), (bytes, [1, 2]), (range, 3), (type, 5),
                  (str, p), (str, Color.RED), (list, {1: 2}.values())):
        r, want = api("vector", f, *a), f(*a)
        assert type(r) is type(want) and r == want, (f, a, r)
    r = api("vector", enumerate, l)
    assert next(r) == (0, 3)
    assert type(api("vector", object)) is object and str(api("vector", ValueError, "x")) == "x"
    fails("ValueError", api, "vector", int, "x")
    fails("TypeError", api, "vector", reversed, 5)
    fails("TypeError", api, "vector", reversed, l, l)
    fails("TypeError", api, "vector", list, 5)
    r = api("vector", list, l)
    r.append(1)
    assert len(l) == 4
    for name, *a in (("split", "a,b", ","), ("startswith", "abc", "ab"), ("startswith", "abc", ("x", "a")), ("join", ",", ["a", "b"]),
                     ("upper", "abc"), ("replace", "aXa", "X", "y"), ("strip", " a "), ("find", "abc", "c", 1), ("encode", "a"),
                     ("format", "{}", p), ("format", "{}-{}", 1, "z"), ("index", [1, 2], 2), ("get", {1: 2}, 1), ("bit_length", 5),
                     ("center", "a", 5), ("__len__", "abc"), ("partition", "a=b", "=")):
        assert api("vector_method", name, *a) == getattr(a[0], name)(*a[1:]), (name, a)
    fails("ValueError: ", api, "vector_method", "index", "abc", "x")
    fails("TypeError", api, "vector_method", "split", "abc", 5)
    fails("TypeError", api, "vector_method", "upper", "abc", 5)
    fails("AttributeError", api, "vector_method", "nope", "abc")
    l = [2]
    api("vector_method", "append", l, 1)
    api("vector_method", "sort", l)
    assert l == [1, 2]

# A setter in C, stored to again and again, until something takes its place.
Open = m.Wide
class Sub(Open): pass
class Own(Open):
    def __setattr__(self, name, value):
        log.append((name, value))
        super().__setattr__(name, value * 2)
def store(o, v): api("setattr", o, "width", v)
for turn in range(30):
    a, b, c = Open(), Sub(), Own()
    for v in 1, 2, 300:
        log.clear()
        store(a, v); store(b, v); store(c, v)
        assert (a.width, b.width, c.width) == (v, v, 2 * v) and log == [("width", v)]
    fails("TypeError", store, a, "x")
    fails("AttributeError", api, "setattr", a, "fixed", 1)
    api("setattr", b, "other", 5)
    assert b.other == 5
    Sub.width = property(lambda self: "mine", lambda self, v: log.append(v))
    log.clear()
    store(b, 8)
    assert log == [8] and b.width == "mine"
    del Sub.width
    store(b, 9)
    assert b.width == 9
    Sub.__setattr__ = lambda self, name, v: log.append(name)
    store(b, 10)
    assert log == [8, "width"] and b.width == 9
    del Sub.__setattr__
    store(b, 11)
    assert b.width == 11

# Lists that C keeps, few and many, short and long, some of which Python code
# writes in while C is in the middle of a call.
def crowd(n, some, size, mode):
    made, rows = list(range(size)), []
    def f(lists, turn):
        assert lists[-1][:1] == [turn], (n, some, size, mode, lists[-1][:1], turn)
        for k in range(turn if n > 1 else 0, max(1, n - 1), max(1, n // some)):
            l = lists[k]
            if mode != "set":
                l.append(turn)
            if mode != "append":
                l[size // 2] = "w%d" % turn
            if mode == "both" and k % 3 == 0:
                l[1:3] = [turn, str(turn), 2.5] if turn % 2 else []
            if mode == "less" and k % 2 == 0:
                del l[-2:]
        rows.append([(i, tuple(l)) for i, l in enumerate(lists) if l != made])
        return None if turn == 7 else 1
    told = api("crowd", n, f, size)
    assert told == rows, (n, some, size, mode)

for n in 1, 3, 8, 9, 20, 40:
    for some in 1, 5, 40:
        for size in 30, 64, 65, 100, 1000:
            for mode in "set", "append", "both", "less":
                if some <= n:
                    crowd(n, some, size, mode)
"#;

const ATTRIBUTES_OF_A_SUBCLASS: &str = r#"
import gc, weakref
def store(o, a, b):
    o.a = a
    o.b = b
def read(o): return o.a, o.b
def bump(o): o.a += 1
def call(o): return o.meth()
def prop(o): return o.prop
def setp(o, v): o.prop = v
def cls_of(o): return o.__class__
def same(o, p): return o.__class__ is p.__class__
def drop(o): del o.a
def has(o): return hasattr(o, 'a'), hasattr(o, 'zz')
def gets(o): return getattr(o, 'a', None), getattr(o, 'zz', 7)
def sets(o, v): setattr(o, 'c', v)
def missing(o): return o.zz
def dct(o): return o.__dict__
def known(o): return o.shared

def kinds():
    out = []
    for Base in (m.Wide, m.Base, m.Vat, m.Table, m.PairOwn):
        class Plain(Base):
            shared = 'class'
            def __init__(self, *a):
                self.a = 1
                self.b = 'two'
            def meth(self): return self.a
            @property
            def prop(self): return self.b
            @prop.setter
            def prop(self, v): self.b = v
        class Under(Plain):
            def __init__(self, *a):
                self.first = a
                super().__init__()
        out += Plain, Under
    return out

def everything(T):
    keep = []
    for i in range(250):
        o = T()
        names = list(vars(o)) if i % 3 == 0 else None
        assert read(o) == (1, 'two')
        if names is not None:
            assert names == (['first'] if 'Under' in T.__name__ else []) + ['a', 'b']
        store(o, i, [i])
        assert read(o) == (i, [i]) and call(o) == i and prop(o) == [i]
        bump(o)
        setp(o, 'set')
        assert read(o) == (i + 1, 'set')
        assert cls_of(o) is T and same(o, o) and not same(o, i)
        assert has(o) == (True, False) and gets(o) == (i + 1, 7)
        assert raised(missing, o) == (
            'AttributeError', f"'{T.__name__}' object has no attribute 'zz'")
        assert known(o) == 'class'
        o.shared = 'own'
        assert known(o) == 'own' and T.shared == 'class'
        del o.shared
        assert known(o) == 'class'
        sets(o, i)
        assert o.c == i
        # From C.
        assert m.api('getattr', o, 'a', None) == i + 1
        m.api('setattr', o, 'late', i)
        assert o.late == i and vars(o)['late'] == i
        drop(o)
        assert has(o) == (False, False) and raised(read, o)[0] == 'AttributeError'
        assert raised(drop, o)[0] == 'AttributeError'
        o.a = 'again'
        assert list(dct(o))[-1] == 'a' and gets(o) == ('again', 7)
        dct(o)['a'] = 'direct'
        assert read(o) == ('direct', 'set')
        o.__dict__ = {'a': 5, 'b': 6}
        assert read(o) == (5, 6) and raised(getattr, o, 'c')[0] == 'AttributeError'
        store(o, 7, 8)
        assert dct(o) == {'a': 7, 'b': 8}
        keep.append(o)
    assert [read(o) for o in keep] == [(7, 8)] * 250
for T in kinds():
    everything(T)

# What a getter or setter of C's answers comes first, and its methods last.
class W(m.Wide):
    def __init__(self, n):
        self.own = n
        self.width = n
def width(o): return o.width
def fixed(o): return o.fixed
def widen(o, n): o.width = n
def fix(o, n): o.fixed = n
def getters():
    for i in range(300):
        o = W(i)
        assert width(o) == fixed(o) == o.own == i and list(vars(o)) == ['own']
        widen(o, i + 1)
        assert width(o) == i + 1 and vars(o) == {'own': i}
        assert raised(fix, o, 1)[0] == 'AttributeError'
        vars(o)['width'] = 'hidden'
        assert width(o) == i + 1
        assert raised(widen, o, 'x')[0] == 'TypeError'
getters()
class D(m.Base): pass
def double(o): return o.double()
def doubles():
    for i in range(300):
        o = D()
        o.n = i
        o.x = i
        assert double(o) == 2 * i and o.x == i and vars(o) == {'x': i}
        o.double = lambda: 'own'
        assert double(o) == 'own'
        del o.double
        assert double(o) == 2 * i
doubles()

# A class with a say of its own.
class Hooked(m.Wide):
    def __getattr__(self, name): return name, self.a
class Sets(m.Wide):
    def __setattr__(self, name, value): super().__setattr__(name, (value,))
class Reads(m.Wide):
    def __getattribute__(self, name):
        v = super().__getattribute__(name)
        return ('read', v) if name == 'a' else v
class Slots(m.Wide):
    __slots__ = ('a', 'b')
def hooks():
    for i in range(300):
        o = Hooked()
        o.a = i
        assert missing(o) == ('zz', i) and has(o) == (True, True)
        o = Sets()
        store(o, i, i)
        assert read(o) == ((i,), (i,))
        sets(o, i)
        assert o.c == (i,)
        o = Reads()
        store(o, i, i)
        assert read(o) == (('read', i), i) and gets(o)[0] == ('read', i)
        o = Slots()
        assert raised(read, o)[0] == 'AttributeError' and has(o) == (False, False)
        store(o, i, 0)
        assert read(o) == (i, 0) and raised(sets, o, 1)[0] == 'AttributeError'
        drop(o)
        assert raised(read, o)[0] == 'AttributeError'
        o = m.Wide()
        assert raised(store, o, 1, 2)[0] == 'AttributeError' and has(o) == (False, False)
hooks()

# Another class for it, and one that changes.
class One(m.Wide):
    def meth(self): return 1, self.a
class Two(m.Wide):
    def meth(self): return 2, self.a
def becomes():
    for i in range(300):
        o = One()
        store(o, i, 0)
        assert call(o) == (1, i)
        o.__class__ = Two
        assert call(o) == (2, i) and cls_of(o) is Two and read(o) == (i, 0)
        o.z = o.a = 5
        assert vars(o) == {'a': 5, 'b': 0, 'z': 5}
    o.meth = lambda: 'own'
    assert call(o) == 'own'
    Two.a = property(lambda self: 'prop')
    assert read(o) == ('prop', 0) and gets(o)[0] == 'prop'
    del Two.a
    assert read(o) == (5, 0)
becomes()

# When they die.
class Holds(m.Vat):
    def __init__(self, *a):
        self.held = Noted()
        self.me = None
def dies():
    Noted.dead = 0
    for i in range(200):
        o = Holds()
        assert Noted.dead == i
        o = None
        assert Noted.dead == i + 1
    refs = []
    for i in range(200):
        o = Holds()
        o.me = [o]
        refs.append(weakref.ref(o))
        o = None
    gc.collect()
    assert Noted.dead == 400 and all(r() is None for r in refs), Noted.dead
    for i in range(200):
        o = Holds()
        o.held = i
    assert Noted.dead == 600
dies()
"#;

/// Strings and bytes, which C and the program have as one object: whoever
/// writes in one, lets go of it, or makes it longer.
const TEXT_THAT_BOTH_SIDES_HAVE: &str = r#"
import gc, sys, threading, tracemalloc
shared = m.shared
class S(str): pass
class B(bytes): pass

class Holder: pass
def fresh(i):
    return ["name%d" % i, "x" * i, "a b c" * (i + 1), str(i) * 40, ("k%d" % i).encode(), b"z" * i, b"\0\xff" * (i + 1)]
for i in range(2, 60):
    for v in fresh(i) + ["\xe9t\xe9" * i, "\u4f60" * i]:
        shared("keep", v)
        h = Holder()
        h.v = v
        d, l, t, g = {"k": v, v: 1}, [v], (v,), (x for x in (v,))
        for got in (h.v, d["k"], [k for k in d][1], l[0], t[0], next(g), (lambda x=v: x)(), max([v]), l.pop(), v[:]):
            assert got is v and shared("is_kept", got), v
        other = v[:1] + v[1:]
        assert other == v and other is not v and not shared("is_kept", other)
        assert shared("where", v)
        assert shared("kept") is v
        del h, d, l, t, g, got
        shared("keep", other)
        assert shared("kept") is other and v == other
shared("drop")
# One count of references.
for v in ("some text %d" % len(sys.argv), b"some bytes %d" % len(sys.argv)):
    base = sys.getrefcount(v)
    counted, more, left = shared("refs", v, sys.getrefcount, None, 50)
    assert counted >= base + 50 and more == 50 and left == 0, (counted, base, more, left)
    assert sys.getrefcount(v) == base
    keep = [v] * 100
    assert sys.getrefcount(v) == base + 100
    del keep
    shared("keep", v)
    assert sys.getrefcount(v) == base + 1
    shared("drop")
    assert sys.getrefcount(v) == base
# One hash.
for i in range(200):
    v = "hash me %d" % i
    h = hash(v)
    assert shared("hash_word", v) == h and hash(v) == h
    w = shared("written", b"hash me %d" % i)
    assert m.api("hash", w) == h and {v: 1}[w] == 1 and w == v
    assert hash(b"%d" % i) == shared("hash_word", b"%d" % i)
# What C writes a character at a time, and lets the program see before it's done.
for n in (0, 1, 2, 7, 8, 9, 40, 300, 5000):
    text = bytes(33 + i % 90 for i in range(n))
    made = shared("written", text)
    assert made == text.decode() and len(made) == n and made.isascii() and type(made) is str
    assert made.encode() == text and hash(made) == hash(text.decode()) and made + "x" == text.decode() + "x"
    assert shared("written_bytes", text) == text
    if n > 1:
        seen = []
        made = shared("written", text, lambda s: seen.append((len(s), s[0], str(s[:n // 2]), s[-1])), None, n // 2)
        assert seen == [(n, "!", text.decode()[:n // 2], "-")], seen
        assert made[:] == text.decode() and made.upper() == text.decode().upper()
# (Not what a string that says it's ASCII may have, but C can write it.)
odd = shared("written", b"caf\xe9")
assert odd == "caf\xe9" and odd[3] == "\xe9" and odd + "!" == "caf\xe9!" and len(odd) == 4
# Longer and shorter, alone and with others.
for text in ("", "a", "abcdef", "ab" * 500):
    n = len(text)
    for i in (0, 1, n, n + 1, n + 100, 4 * n + 5000):
        for j in (0, 1, n, i + 1, 3 * i):
            want = text[:i] + "+" * (i - n)
            want = want[:j] + "+" * (j - i)
            made, was = shared("resized", text, False, None, i, j)
            assert made == want and hash(made) == hash(want) and was is None, (n, i, j)
            made, was = shared("resized", text, True, None, i, j)
            assert made == want and was == text and len(was) == n, (n, i, j)
            assert shared("resized_bytes", text.encode(), None, None, i, j) == want.encode()
for left, right in (("", "abc"), ("abc", ""), ("abc", "\xe9"), ("\xe9", "abc"), ("ab" * 100, "c"), ("x", "\u4f60"),
                    ("ab" * 100, "\U0001f600"), (b"", b"abc"), (b"abc", b""), (b"ab" * 100, b"\xff\0")):
    for times in (0, 1, 2, 3, 10, 400):
        made, half = shared("appended", left, right, True, times)
        assert made == left + right * times and len(made) == len(left) + len(right) * times
        assert half == (left + right * (times // 2) if times else None), (left, right, times)
        made, half = shared("appended", left, right, False, times)
        assert made == left + right * times and half is None
        made += right
        assert made == left + right * (times + 1)
        assert shared("where", made)
# The program makes longer what C had, and has.
for both in (False, True):
    text = "".join(["be", "gin"])
    for i in range(300):
        shared("keep", text)
        assert shared("is_kept", text)
        if not both:
            shared("drop")
        text += "abc"[i % 3]
        if both:
            assert shared("kept") == "begin" + ("abc" * 100)[:i]
    assert text == "begin" + "abc" * 100
    shared("drop")
text = "".join(["be", "gin"])
shared("keep", text); shared("drop")
text += "\xe9"
shared("keep", text)
assert shared("kept") is text and text == "begin\xe9" and m.chars("item", text, None, None, 5)[0] == "\xe9"
shared("drop")
# What a dictionary lends is what it has.
for v in ("a value %d" % len(sys.argv), b"a value %d" % len(sys.argv), ("t",), [1]):
    d = {"k": v, "j": 1, "text": "text"}
    shared("keep", v)
    assert shared("lends", d, "k", v) == 3 and shared("lends", d, "j", v) == 0, v
    d["k"] = "another"
    assert shared("lends", d, "k", v) == 0 and shared("kept") == v
    assert m.api("dict_get", d, "k") is d["k"]
    m.api("dict_set", d, "k", v)
    assert d["k"] is v and shared("lends", d, "k", v) == 3
    m.api("dict_del", d, "k")
    assert m.api("dict_get", d, "k") is None or "k" not in d
shared("drop")
# Names.
for name in ("an_interned_name", "another one, with spaces", ""):
    name = "".join(list(name))
    assert shared("interned", name, sys.intern(name)) == 3
    assert shared("interned", "".join(list(name)), sys.intern(name)) == 3
assert shared("endless", None, None, None, 0) if False else raised(shared, "endless")[0] == "MemoryError"
assert raised(shared, "endless", None, None, None, 1)[0] in ("MemoryError", "OverflowError")
# Subclasses aren't shared, and have their text all the same.
for v in (S("sub text"), B(b"sub bytes"), S("\xe9")):
    shared("keep", v)
    assert shared("kept") is v and shared("where", v) and type(shared("kept")) is type(v)
shared("drop")
# Traced while C has them.
tracemalloc.start()
kept = ["traced %d" % i for i in range(200)] + [b"traced %d" % i for i in range(200)]
for v in kept:
    shared("keep", v)
assert tracemalloc.get_object_traceback(kept[0]) is not None
now = tracemalloc.get_traced_memory()[0]
del kept, v
shared("drop")
gc.collect()
assert tracemalloc.get_traced_memory()[0] < now
tracemalloc.stop()
# On other threads.
def work(n, bad):
    try:
        for i in range(3000):
            v = "thread %d %d" % (n, i)
            t = (v, v.encode())
            d = {v: t[1]}
            assert m.api("dict_get", d, v) is t[1]
            made, half = shared("appended", v, "x", True, 6)
            assert made == v + "x" * 6 and half == v + "x" * 3
            assert m.api("list", t) == [v, v.encode()] and m.api("tuple", [v, v])[0] is v
    except BaseException as e:
        bad.append(e)
        raise
bad = []
threads = [threading.Thread(target=work, args=(n, bad)) for n in range(4)]
for t in threads: t.start()
for t in threads: t.join()
assert not bad, bad
"#;

const WHAT_A_CONSTRUCTOR_IS_GIVEN: &str = r#"
import abc
Vat, Cask = m.Vat, m.Cask
Tagged = m.Tagged('Sort', (), {'TAG': 1})

class Sub(Vat):
    pass
class Init(Vat):
    def __init__(self, *args, **kwargs):
        self.own = args, kwargs
class New(Vat):
    def __new__(cls, *args, **kwargs):
        self = super().__new__(cls, *args)
        self.made = True
        return self
class Both(Vat):
    def __new__(cls, a):
        return super().__new__(cls, a, by=1)
    def __init__(self, a):
        super().__init__(a, 2)
class Counted(type):
    calls = 0
    def __call__(cls, *args, **kwargs):
        Counted.calls += 1
        return super().__call__(*args, **kwargs)
class Abstract(Vat, metaclass=abc.ABCMeta):
    pass
class Needs(Vat, metaclass=abc.ABCMeta):
    @abc.abstractmethod
    def f(self): pass
class ByMeta(Vat, metaclass=Counted):
    pass
def look(v):
    # (CPython gives an empty dictionary for `**{}`, and null for no `**`.)
    return type(v).__name__, (v.given[0], v.given[1] or None), v.inits, v.seen

def none(T): return T()
def one(T, a): return T(a)
def two(T, a, b): return T(a, b)
def named(T, a, b): return T(a, by=b)
def names(T, a, b): return T(x=a, y=b)
def spread(T, args, kwargs): return T(*args, **kwargs)
def attr(o, a): return o.T(a)

class Space:
    pass

def all_of(T):
    space = Space()
    space.T = T
    name = T.__name__
    a, b = object(), [1]
    for i in range(400):
        assert look(none(T)) == (name, ((), None), 1, True)
        assert look(one(T, i)) == (name, ((i,), None), 1, True)
        assert look(two(T, a, b)) == (name, ((a, b), None), 1, True)
        assert look(named(T, a, i)) == (name, ((a,), {'by': i}), 1, True)
        assert look(names(T, a, b)) == (name, ((), {'x': a, 'y': b}), 1, True)
        assert look(spread(T, (a, i), {})) == (name, ((a, i), None), 1, True)
        assert look(spread(T, [i], {'k': b})) == (name, ((i,), {'k': b}), 1, True)
        assert look(attr(space, i)) == (name, ((i,), None), 1, True)

for T in (Vat, Cask, Sub, Abstract):
    all_of(T)
all_of(ByMeta)
assert Counted.calls == 3200, Counted.calls

# What goes wrong, and what `tp_new` returns that isn't new.
def goes_wrong(T):
    for i in range(300):
        assert raised(one, T, 'fail in new') == ('KeyError', "'new'")
        assert raised(one, T, 'fail in init') == ('ValueError', 'init')
        assert raised(named, T, 'fail in init', i) == ('ValueError', 'init')
        assert two(T, 'given', i) is i
        assert two(T, 'given', None) is None
        old = T(5)
        assert old.inits == 1
        assert two(T, 'given', old) is old and old.inits == 2 and old.seen is False
        old = Noted()
        assert two(T, 'given', old) is old
for T in (Vat, Cask, Sub):
    goes_wrong(T)
def given_a_subclass():
    for i in range(300):
        o = Init(1)
        assert o.own == ((1,), {}) and o.inits == 0
        # (Its own `__init__` runs, with this call's arguments.)
        assert two(Vat, 'given', o) is o and o.own == (('given', o), {}), o.own
        o.own = None
given_a_subclass()

def python_halves():
    for i in range(300):
        o = one(Init, i)
        assert o.given == ((i,), None) and o.inits == 0 and o.own == ((i,), {})
        o = named(Init, i, 2)
        assert o.given == ((i,), {'by': 2}) and o.inits == 0 and o.own == ((i,), {'by': 2})
        o = named(New, i, 3)
        assert o.given == ((i,), None) and o.inits == 1 and o.made and not o.seen
        o = one(Both, i)
        assert o.given == ((i,), {'by': 1}) and o.inits == 1
        assert raised(two, Both, 1, 2)[0] == 'TypeError'
        assert raised(none, Init) is None
python_halves()
class Answers(Vat):
    def __init__(self, x):
        self.x = Noted()
        if x == 'raise':
            raise KeyError(x)
        return x
class Many(Vat):
    def __init__(self, a, b=2, *rest, c=3, **more):
        self.all = a, b, rest, c, more
class Deep(Init):
    def __init__(self, a):
        super().__init__(a, a)
        self.deep = type(self)(a - 1) if a else None
def python_inits():
    Noted.dead = 0
    for i in range(300):
        assert one(Answers, None).inits == 0
        assert raised(one, Answers, i) == (
            'TypeError', "__init__() should return None, not 'int'")
        assert raised(one, Answers, 'raise') == ('KeyError', "'raise'")
        assert raised(none, Answers)[0] == raised(two, Answers, 1, 2)[0] == 'TypeError'
        assert one(Many, i).all == (i, 2, (), 3, {})
        assert spread(Many, (i, 1, 2, 3), {}).all == (i, 1, (2, 3), 3, {})
        assert spread(Many, (i,), {'c': 4, 'd': 5}).all == (i, 2, (), 4, {'d': 5})
        assert named(Many, i, 6).all == (i, 2, (), 3, {'by': 6})
        assert raised(none, Many)[0] == 'TypeError'
        d = one(Deep, 3)
        assert d.own == ((3, 3), {}) and d.deep.deep.deep.deep is None
    assert Noted.dead == 900, Noted.dead
python_inits()

# A class that changes between calls.
def changes():
    class T(Vat):
        pass
    for i in range(200):
        o = one(T, i)
        assert o.inits == 1
    T.__init__ = lambda self, a: setattr(self, 'late', a)
    for i in range(200):
        o = one(T, i)
        assert o.inits == 0 and o.late == i
    del T.__init__
    for i in range(200):
        o = one(T, i)
        assert o.inits == 1 and not hasattr(o, 'late')
    T.__new__ = lambda cls, a: ('new', a)
    for i in range(200):
        assert one(T, i) == ('new', i)
    del T.__new__
    for i in range(200):
        assert one(T, i).inits == 1
changes()
def metaclass_changes():
    class Meta(type):
        pass
    class T(Vat, metaclass=Meta):
        pass
    for i in range(200):
        assert one(T, i).inits == 1
        assert named(T, i, 1).inits == 1
    Meta.__call__ = lambda cls, *a, **k: (cls, a, k)
    for i in range(200):
        assert one(T, i) == (T, (i,), {})
        assert named(T, i, 1) == (T, (i,), {'by': 1})
    del Meta.__call__
    for i in range(200):
        assert one(T, i).inits == 1
metaclass_changes()

# Through a metaclass of C's.
def by_c():
    for i in range(300):
        assert type(none(Tagged)) is Tagged and none(Tagged).mark() == 77
        assert type(named(Tagged, 1, 2)) is Tagged
        assert type(names(Tagged, 1, 2)) is Tagged
by_c()

# What the arguments hold is let go of.
def lets_go():
    Noted.dead = 0
    for i in range(300):
        one(Vat, Noted())
        named(Cask, Noted(), Noted())
        one(Sub, Noted())
        raised(two, Vat, 'fail in new', Noted())
        raised(two, Vat, 'fail in init', Noted())
lets_go()
assert Noted.dead == 1800, Noted.dead

# What kinds of types and attributes they are.
IMMUTABLE, HEAP, BASE = 1 << 8, 1 << 9, 1 << 10
def kinds(T):
    return tuple(bool(T.__flags__ & f) for f in (IMMUTABLE, HEAP, BASE))
assert kinds(Vat) == (False, True, True)
assert kinds(Cask) == (True, True, False)
assert kinds(m.Num) == (True, False, False)
assert kinds(m.Base) == (True, False, True)
assert kinds(Sub) == (False, True, True)
assert raised(setattr, Cask, 'x', 1) == (
    'TypeError', "cannot set 'x' attribute of immutable type '_values.Cask'")
Vat.extra = 1
assert Sub.extra == 1
del Vat.extra
try:
    class Bad(Cask): pass
    raise AssertionError('a subclass of a final type')
except TypeError as e:
    assert str(e) == "type '_values.Cask' is not an acceptable base type", e
for T in (Vat, Cask):
    name = '_values.' + T.__name__
    d = T.__dict__
    assert type(d['given']).__name__ == 'getset_descriptor'
    assert type(d['inits']).__name__ == type(d['seen']).__name__ == 'member_descriptor'
    assert repr(T.given) == "<attribute 'given' of '%s' objects>" % name
    assert repr(T.inits) == "<member 'inits' of '%s' objects>" % name
    assert not isinstance(T.given, property) and not isinstance(T.inits, property)
    assert T.given.__doc__ == 'what it was made with' and T.inits.__doc__ is None
    assert T.given.__objclass__ is T and T.given.__qualname__ == T.__name__ + '.given'
    assert T.given.__get__(T(1)) == ((1,), None)
    assert raised(setattr, T(), 'given', 1)[0] == 'AttributeError'
    assert raised(setattr, T(), 'inits', 1)[0] == 'AttributeError'
assert repr(m.Num.half) == "<attribute 'half' of '_values.Num' objects>"
import inspect
for T in (Vat, Cask, m.Base):
    new = T.__dict__['__new__']
    assert new.__self__ is T and new.__qualname__ == T.__name__ + '.__new__', T
    assert new.__module__ is None and type(new) is type(len)
    assert str(inspect.signature(new)) == '(*args, **kwargs)', inspect.signature(new)
assert repr(m.Num.item) == "<method 'item' of '_values.Num' objects>"
assert repr(property()).startswith('<property object at 0x')

# Functions that the newest wheels call.
var, other = contextvars.ContextVar('var', default=0), contextvars.ContextVar('other')
for i in range(300):
    first = m.api('context_set', var, i)
    second = m.api('context_set', var, 'second')
    assert type(first) is contextvars.Token and var.get() == 'second'
    assert first.old_value is contextvars.Token.MISSING and second.old_value == i
    assert m.api('context_reset', var, second) == 0 and var.get() == i
    assert m.context(var) == i
    assert raised(m.api, 'context_reset', other, first)[0] == 'ValueError'
    assert raised(m.api, 'context_reset', var, second)[0] == 'RuntimeError'
    assert m.api('context_reset', var, first) == 0 and var.get() == 0
    assert m.context(var) == 0
    assert raised(m.api, 'context_reset', var, 1) == (
        'TypeError', 'an instance of Token was expected')
    assert raised(m.api, 'context_reset', 1, first) == (
        'TypeError', 'an instance of ContextVar was expected')
    assert raised(m.api, 'context_set', 1, first) == (
        'TypeError', 'an instance of ContextVar was expected')
    assert m.api('append_and_del', 'a' * i, 'b') == 'a' * i + 'b'
    assert m.api('dict_getstrwe', {'k': i}, 'k') == i
    assert m.api('dict_getstrwe', {'k': i}, 'j') == 'nothing'
    assert m.api('is', None, None) == (1, 1, 0, 0)
    assert m.api('is', True, None) == (0, 0, 1, 0)
    assert m.api('is', False, True) == (0, 0, 0, 1)
"#;

const WHAT_AN_EVENT_LOOP_CALLS: &str = r#"
import collections, gc, sys, weakref

api = m.api
deque = collections.deque

# Methods and functions that run no Python code, called by C.
class Quiet(deque): pass
class Own(deque):
    def append(self, x): deque.append(self, ("own", x))
    def __len__(self): return 100 + deque.__len__(self)
class Changes(deque): pass

for turn in range(80):
    for cls in deque, Quiet:
        d = cls()
        for i in range(5):
            assert api("vector_method", "append", d, i) is None
            assert api("vector_method", "appendleft", d, -i) is None
            assert m.op("len", d) == len(d) == 2 * i + 2
        assert list(d) == [-4, -3, -2, -1, 0, 0, 1, 2, 3, 4]
        assert api("vector_method", "popleft", d) == -4 and api("vector_method", "pop", d) == 4
        first, last, put = d.popleft, d.pop, d.append
        assert api("vector", first) == -3 and api("vector", last) == 3 and api("vector", put, "x") is None
        assert api("vector_method", "clear", d) is None and m.op("len", d) == 0
        assert raised(api, "vector_method", "popleft", d) == raised(deque().popleft) == ("IndexError", "pop from an empty deque")
        assert raised(api, "vector", first) == ("IndexError", "pop from an empty deque")
        assert raised(api, "vector_method", "append", d)[0] == "TypeError"
        assert raised(api, "vector_method", "append", d, 1, 2)[0] == "TypeError"
        assert raised(api, "vector", put)[0] == "TypeError"
        assert raised(api, "vector_method", "nothing", d)[0] == "AttributeError"
        assert api("vector_method", "extend", d, (x * 2 for x in range(3))) is None and list(d) == [0, 2, 4]
        assert api("vector_method", "index", d, 2) == 1 and api("vector_method", "count", d, 4) == 1
    d = Own()
    api("vector_method", "append", d, 1)
    assert list(d) == [("own", 1)] and m.op("len", d) == 101
    # An attribute of the object's own, and a class that changes.
    d = Quiet()
    d.append = lambda x: ("shadow", x)
    assert api("vector_method", "append", d, 1) == ("shadow", 1) and not d
    d = Changes()
    api("vector_method", "append", d, 1)
    assert m.op("len", d) == 1
    Changes.append = lambda self, x: ("changed", x)
    Changes.__len__ = lambda self: 7
    assert api("vector_method", "append", d, 1) == ("changed", 1) and m.op("len", d) == 7
    del Changes.append, Changes.__len__
    api("vector_method", "append", d, 1)
    assert list(d) == [1, 1] and m.op("len", d) == 2
    d = deque(maxlen=2)
    for i in range(4): api("vector_method", "append", d, i)
    assert list(d) == [2, 3]
    # What goes with a call runs its finalizer.
    before = Noted.dead
    d = deque(maxlen=1)
    api("vector_method", "append", d, Noted())
    assert Noted.dead == before
    api("vector_method", "append", d, Noted())
    assert Noted.dead == before + 1
    api("vector_method", "popleft", d)
    assert Noted.dead == before + 2
    # The built-in containers' own.
    xs, seen, e = [], set(), {}
    api("vector_method", "append", xs, turn); api("vector", xs.append, 2)
    api("vector_method", "add", seen, turn); api("vector", seen.add, 2)
    assert xs == [turn, 2] and seen == {turn, 2} and api("vector_method", "get", e, 1, "no") == "no"

# Contexts that C makes for each callback, and lets go of.
var = contextvars.ContextVar("var", default="none")
other = contextvars.ContextVar("other")
def put(value):
    def f():
        before = var.get()
        var.set(value)
        return before, var.get(), other.get("unset")
    return f
kept = []
for turn in range(300):
    assert api("context_run", put(turn), False) == ("none", turn, "unset")
    assert var.get() == "none"
    if turn % 50 == 0:
        kept.append((turn, api("context_run", put(turn), True)))
    for value, c in kept:
        assert type(c) is contextvars.Context and c[var] == value and len(c) == 1 and list(c) == [var]
    assert len({id(c) for value, c in kept}) == len(kept)
token = other.set("outer")
assert api("context_run", put(1), False) == ("none", 1, "outer")
other.reset(token)
assert api("context_run", put(1), False) == ("none", 1, "unset")
assert raised(api, "context_run", lambda: 1 // 0, False)[0] == "ZeroDivisionError"
assert var.get() == "none"

# What a context has goes with it, or stays with who has the context.
for turn in range(60):
    before = Noted.dead
    api("context_run", lambda: var.set(Noted()) and None, False)
    assert Noted.dead == before + 1, (turn, Noted.dead - before)
    c = api("context_run", lambda: var.set(Noted()) and None, True)
    w = weakref.ref(c)
    assert Noted.dead == before + 1 and type(c[var]) is Noted and w() is c
    del c
    assert Noted.dead == before + 2 and w() is None
    # (One that the caller keeps from inside, and one in a cycle.)
    inside = []
    api("context_run", lambda: inside.append(contextvars.copy_context()), False)
    assert len(inside[0]) == 0 and inside[0].run(put(5)) == ("none", 5, "unset")
    api("context_run", lambda: var.set(put) and None, True).run(lambda: var.set(var))
gc.collect()
def nested(n):
    if n == 0: return var.get()
    def f():
        assert var.get() == (n + 1 if n < 20 else "none")
        var.set(n)
        r = nested(n - 1)
        assert var.get() == n
        return r
    return api("context_run", f, False)
for turn in range(20): assert nested(20) == 1

# A trace function in C hears of every frame, whatever its `f_trace` is, and
# `sys.gettrace` tells of the object that goes with it.
def work(n):
    t = 0
    for i in range(n):
        t += i
    return t
def sets(own):
    sys._getframe().f_trace = own
    assert sys.gettrace() is log
    x = 1
    return x
heard = []
for turn in range(40):
    log = []
    m.api("traced", log, lambda: work(3))
    first = work.__code__.co_firstlineno
    assert [(w, line - first, v) for w, name, line, v in log if name == "work"] == [
        (0, 0, None), (2, 1, None), (2, 2, None), (2, 3, None), (2, 2, None), (2, 3, None), (2, 2, None),
        (2, 3, None), (2, 2, None), (2, 4, None), (3, 4, 3)], log
    for own in (lambda *a: heard.append(a)), None:
        log = []
        m.api("traced", log, lambda: sets(own))
        first = sets.__code__.co_firstlineno
        assert [(w, line - first) for w, name, line, v in log if name == "sets"] == [
            (0, 0), (2, 1), (2, 2), (2, 3), (2, 4), (3, 4)], log
    log = []
    m.api("profiled", log, lambda: [sys.getprofile() is log, len("abc")])
    assert log[0][:2] == (0, "<lambda>") and log[-1][0] == 3 and log[-1][3] == [True, 3], log
    assert [w for w, name, line, v in log if w > 3] == [4, 6, 4, 6], log
assert not heard and sys.gettrace() is None and sys.getprofile() is None
"#;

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
        ("attributes_and_classes", ATTRIBUTES_AND_CLASSES),
        ("keywords", KEYWORDS),
        ("loops_over_an_array", LOOPS_OVER_AN_ARRAY),
        ("calls_through_a_name", CALLS_THROUGH_A_NAME),
        ("tuples", TUPLES),
        ("lists", LISTS),
        ("a_list_that_both_sides_write", A_LIST_THAT_BOTH_SIDES_WRITE),
        ("objects_that_own_others", OBJECTS_THAT_OWN_OTHERS),
        ("numbers_text_sets_and_dicts", NUMBERS_TEXT_SETS_AND_DICTS),
        ("calls_from_c", CALLS_FROM_C),
        (
            "callables_of_the_extensions_own",
            CALLABLES_OF_THE_EXTENSIONS_OWN,
        ),
        ("probes_and_conversions", PROBES_AND_CONVERSIONS),
        ("objects_that_c_has_seen", OBJECTS_THAT_C_HAS_SEEN),
        ("errors_that_end_loops", ERRORS_THAT_END_LOOPS),
        ("one_after_another", ONE_AFTER_ANOTHER),
        ("slots_from_compiled_code", SLOTS_FROM_COMPILED_CODE),
        ("kept_between_calls", KEPT_BETWEEN_CALLS),
        ("constants_and_stores", CONSTANTS_AND_STORES),
        ("lists_that_c_reads_by_macros", LISTS_THAT_C_READS_BY_MACROS),
        (
            "bound_methods_and_parsed_keywords",
            BOUND_METHODS_AND_PARSED_KEYWORDS,
        ),
        ("dictionaries_and_sets", DICTIONARIES_AND_SETS),
        ("methods_calls_and_attributes", METHODS_CALLS_AND_ATTRIBUTES),
        ("errors_texts_and_buffers", ERRORS_TEXTS_AND_BUFFERS),
        (
            "methods_and_classes_of_the_extensions_own",
            METHODS_AND_CLASSES_OF_THE_EXTENSIONS_OWN,
        ),
        ("callbacks_of_every_signature", CALLBACKS_OF_EVERY_SIGNATURE),
        ("star_calls_into_c", STAR_CALLS_INTO_C),
        ("c_calls_of_c_functions", C_CALLS_OF_C_FUNCTIONS),
        ("capsules", CAPSULES),
        ("imports_from_c", IMPORTS_FROM_C),
        ("stores_on_objects_of_c", STORES_ON_OBJECTS_OF_C),
        ("attributes_by_text", ATTRIBUTES_BY_TEXT),
        (
            "slots_of_classes_that_python_makes",
            SLOTS_OF_CLASSES_THAT_PYTHON_MAKES,
        ),
        ("errors_that_c_clears", ERRORS_THAT_C_CLEARS),
        ("keywords_of_c_calls", KEYWORDS_OF_C_CALLS),
        ("lists_that_c_keeps", LISTS_THAT_C_KEEPS),
        ("built_and_left_alone", BUILT_AND_LEFT_ALONE),
        (
            "lists_that_a_dictionary_keeps",
            LISTS_THAT_A_DICTIONARY_KEEPS,
        ),
        (
            "lists_in_a_list_that_a_dictionary_keeps",
            LISTS_IN_A_LIST_THAT_A_DICTIONARY_KEEPS,
        ),
        ("what_changes_while_c_asks", WHAT_CHANGES_WHILE_C_ASKS),
        ("classes_as_keys", CLASSES_AS_KEYS),
        ("all_of_a_sequence", ALL_OF_A_SEQUENCE),
        ("what_c_is_told_and_asks_for", WHAT_C_IS_TOLD_AND_ASKS_FOR),
        ("fresh_ones_in_fresh_ones", FRESH_ONES_IN_FRESH_ONES),
        ("checks_and_conversions", CHECKS_AND_CONVERSIONS),
        (
            "functions_of_the_extensions_own",
            FUNCTIONS_OF_THE_EXTENSIONS_OWN,
        ),
        ("numbers_that_c_works_out", NUMBERS_THAT_C_WORKS_OUT),
        ("maps_over_c_functions", MAPS_OVER_C_FUNCTIONS),
        ("objects_that_c_uses_again", OBJECTS_THAT_C_USES_AGAIN),
        ("slots_copied_from_builtins", SLOTS_COPIED_FROM_BUILTINS),
        ("numbers_that_c_writes", NUMBERS_THAT_C_WRITES),
        ("slots_that_c_asks_for", SLOTS_THAT_C_ASKS_FOR),
        ("lists_that_only_c_has", LISTS_THAT_ONLY_C_HAS),
        ("keys_that_c_hashes", KEYS_THAT_C_HASHES),
        ("methods_through_their_class", METHODS_THROUGH_THEIR_CLASS),
        ("one_object_for_c", ONE_OBJECT_FOR_C),
        ("text_by_its_characters", TEXT_BY_ITS_CHARACTERS),
        ("what_c_keeps_and_sees", WHAT_C_KEEPS_AND_SEES),
        ("lists_of_lists_that_c_writes", LISTS_OF_LISTS_THAT_C_WRITES),
        ("what_c_lets_go_of", WHAT_C_LETS_GO_OF),
        ("sequences_and_their_copies", SEQUENCES_AND_THEIR_COPIES),
        ("functions_that_wheels_call", FUNCTIONS_THAT_WHEELS_CALL),
        ("classes_that_c_generates", CLASSES_THAT_C_GENERATES),
        ("cycles_through_c", CYCLES_THROUGH_C),
        ("what_runs_no_code", WHAT_RUNS_NO_CODE),
        ("answers_without_a_detour", ANSWERS_WITHOUT_A_DETOUR),
        ("attributes_of_classes", ATTRIBUTES_OF_CLASSES),
        ("attributes_of_objects", ATTRIBUTES_OF_OBJECTS),
        ("buffers_by_the_type", BUFFERS_BY_THE_TYPE),
        ("attributes_of_a_subclass", ATTRIBUTES_OF_A_SUBCLASS),
        ("what_a_constructor_is_given", WHAT_A_CONSTRUCTOR_IS_GIVEN),
        ("text_that_both_sides_have", TEXT_THAT_BOTH_SIDES_HAVE),
        ("what_an_event_loop_calls", WHAT_AN_EVENT_LOOP_CALLS),
        (
            "formats_numbers_and_metaclasses",
            FORMATS_NUMBERS_AND_METACLASSES,
        ),
        (
            "names_that_change_between_calls",
            NAMES_THAT_CHANGE_BETWEEN_CALLS,
        ),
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
