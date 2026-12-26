"""A name bound again lets go of its old value there and then: its
finalizer and weak reference callbacks run before the next instruction, in a
module's body, a class's, and code run by exec(), as in a function's."""

import unittest

TOP = """
import weakref
log = []
class Drop:
    def __init__(self, n=0): self.n = n
    def __del__(self): log.append(self.n)
seen = []
def note(what):
    seen.append((what, log[:]))
    del log[:]

r = Drop('none')
r = None
seen.append(('none', log[:])); del log[:]
r = Drop('int')
r = 5
seen.append(('int', log[:])); del log[:]
r = Drop('first')
r = Drop('second')
seen.append(('other', log[:])); del log[:]
r = None
del log[:]
q = r = Drop('two')
r = None
seen.append(('held', log[:]))
q = None
seen.append(('two', log[:])); del log[:]
r = [Drop('in a list')]
r = ()
seen.append(('list', log[:])); del log[:]
r = Drop('weak')
w = weakref.ref(r, lambda _: log.append('gone'))
r = None
seen.append(('weak', log[:], w())); del log[:]
x, y = Drop('x'), Drop('y')
x, y = y, x
seen.append(('swap', log[:]))
x = y = None
seen.append(('both', sorted(log))); del log[:]
for i in range(3):
    v = Drop(i)
seen.append(('loop', log[:])); del log[:]
v = None
del log[:]
for i in range(300):
    v = Drop(i)
    if log != ([] if i == 0 else [i - 1]): seen.append(('hot loop', i, log[:]))
    del log[:]
v = None
del log[:]
class C:
    a = Drop('class')
    a = 1
    seen.append(('class', log[:])); del log[:]
def set_global():
    global g
    g = Drop('global')
    g = None
    return log[:]
for i in range(300):
    got = set_global()
    if got != ['global']: seen.append(('global', i, got))
    del log[:]
"""

WANT = [
    ("none", ["none"]),
    ("int", ["int"]),
    ("other", ["first"]),
    ("held", []),
    ("two", ["two"]),
    ("list", ["in a list"]),
    ("weak", ["weak", "gone"], None),
    ("swap", []),
    ("both", ["x", "y"]),
    ("loop", [0, 1]),
    ("class", ["class"]),
]


class NameStores(unittest.TestCase):
    def test_module_body(self):
        for _ in range(3):
            space = {"__name__": "body"}
            exec(compile(TOP, "<body>", "exec"), space)
            self.assertEqual(space["seen"], WANT)

    def test_with_locals_of_its_own(self):
        # (A class's body would look for `Drop` among the globals.)
        source = "global log, seen\n" + TOP[: TOP.index("class C:")]
        for _ in range(3):
            space, own = {"__name__": "body"}, {}
            exec(compile(source, "<body>", "exec"), space, own)
            self.assertEqual(space["seen"], WANT[:-1])


if __name__ == "__main__":
    unittest.main()
