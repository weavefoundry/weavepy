"""`threading.Condition` over a `Lock`, an `RLock` and a lock written in
Python keeps its attributes and behavior whichever lock it wraps, and a
site that reads a native method off instances of two classes in turn
(`self._lock.__exit__` of a `Lock` here and an `RLock` there) binds each
to its own receiver."""
import collections
import threading


class PyLock:
    """A lock written in Python, without the optional helper methods."""

    def __init__(self):
        self._l = threading.Lock()
        self.entered = 0

    def acquire(self, blocking=True, timeout=-1):
        self.entered += 1
        return self._l.acquire(blocking, timeout)

    def release(self):
        self._l.release()

    def locked(self):
        return self._l.locked()

    def __enter__(self):
        return self.acquire()

    def __exit__(self, *args):
        self.release()


def attrs_of(cond):
    return sorted(vars(cond))


BASE = ["_lock", "_waiters", "acquire", "locked", "release"]
r = threading.Condition()
l = threading.Condition(threading.Lock())
p = threading.Condition(PyLock())
assert attrs_of(l) == BASE, attrs_of(l)
assert attrs_of(p) == BASE, attrs_of(p)
assert attrs_of(r) == sorted(BASE + ["_acquire_restore", "_is_owned", "_release_save"]), attrs_of(r)
for c in (r, l, p):
    assert type(c._waiters) is collections.deque and not c._waiters
    assert c.acquire == c._lock.acquire and c.release == c._lock.release
    # Attributes set later land beside the rest.
    c.extra = 1
    assert "extra" in vars(c) and c.extra == 1
    del c.extra
    assert "extra" not in vars(c)


def enter_exit(c):
    with c:
        return c._is_owned()


def notify_under(c):
    with c:
        c.notify()
        c.notify_all()
    return True


def exits(lock):
    lock.acquire()
    f = lock.__exit__
    f(None, None, None)
    return f.__self__ is lock


def bound(lock):
    return lock.acquire, lock.release


locks = [threading.Lock(), threading.RLock()]
for i in range(3000):
    for c in (r, l, p):
        assert enter_exit(c) is True
        assert notify_under(c) is True
        assert not c._is_owned()
    for lock in locks:
        assert exits(lock)
        a, rel = bound(lock)
        assert a.__self__ is lock and rel.__self__ is lock
        assert a(False) is True
        rel()
        if isinstance(lock, type(locks[0])):
            assert not lock.locked()
assert p._lock.entered >= 6000

# Without the lock held, notify raises whichever lock it is.
for c in (r, l, p):
    try:
        c.notify()
    except RuntimeError:
        pass
    else:
        raise AssertionError("notify without the lock")

# A waiter is woken through each kind.
for make in (threading.Condition, lambda: threading.Condition(threading.Lock())):
    c = make()
    state = []

    def waiter(c=c, state=state):
        with c:
            while not state:
                c.wait(5)
            state.append("seen")

    t = threading.Thread(target=waiter)
    t.start()
    with c:
        state.append("go")
        c.notify()
    t.join(10)
    assert state == ["go", "seen"], state
print("ok")
