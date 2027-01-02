"""A set mutated from an element's `__eq__` while another operation holds it.

The mutation waits for the set's next in-place change, which applies it
first. It never reaches another set: a set that dies with a mutation
pending drops it, so a new set at the same address keeps everything added
to it.
"""

armed = False


class Bad:
    def __hash__(self):
        return 1

    def __eq__(self, other):
        if armed:
            victim.clear()
        return True


class K:
    def __init__(self, v):
        self.v = v

    def __hash__(self):
        return self.v


def defer_clear():
    global armed, victim
    armed = False
    victim = {Bad(), Bad()}
    armed = True
    try:
        Bad() in victim
    finally:
        armed = False


for _ in range(200):
    defer_clear()
    k = K(7)
    victim.add(k)
    assert victim == {k}, victim

for _ in range(200):
    defer_clear()
    victim = None
    for j in range(50):
        f = set()
        f.add(K(j))
        f.add(K(-j - 1))
        assert len(f) == 2, f


def hot(n):
    """The same from code that runs long enough to be compiled: an
    instance key, a `str` key and a `discard` each apply the waiting
    mutation first."""
    global victim
    for _ in range(n):
        defer_clear()
        k = K(7)
        victim.add(k)
        assert victim == {k}, victim
        defer_clear()
        victim.add("x")
        assert victim == {"x"}, victim
        defer_clear()
        victim.discard(3)
        assert not victim, victim
        defer_clear()
        try:
            victim.remove(3)
        except KeyError:
            pass
        else:
            raise AssertionError("remove found a key")
        victim.add(5)
        assert victim == {5}, victim
        defer_clear()
        victim |= {3}
        assert victim == {3}, victim
        defer_clear()
        victim -= {3}
        assert not victim, victim
        defer_clear()
        victim.difference_update([3])
        assert not victim, victim
        defer_clear()
        victim.update((4,))
        assert victim == {4}, victim
        defer_clear()
        try:
            victim.pop()
        except KeyError:
            pass
        else:
            raise AssertionError("pop found a key")


hot(6000)
print("ok")
