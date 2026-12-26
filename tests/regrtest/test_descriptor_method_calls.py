"""`obj.attr(args)` where the class resolves `attr` to a descriptor
written in Python: compiled code calls the descriptor's `__get__` and then
its result, as the interpreter does. The results, an instance attribute
that shadows a non-data descriptor, a descriptor swapped or removed on the
class, a `__get__` that raises, receivers of several classes at one site,
and the order finalizers run in all match a plain attribute read followed
by a call."""
import unittest

N = 6000


class Bound:
    __slots__ = ("func", "obj")

    def __init__(self, func, obj):
        self.func = func
        self.obj = obj

    def __call__(self, *args):
        return self.func(self.obj, *args)


class Method:
    """A non-data descriptor: an instance attribute shadows it."""

    def __init__(self, func):
        self.func = func

    def __get__(self, obj, objtype=None):
        if obj is None:
            return self
        return Bound(self.func, obj)


class DataMethod(Method):
    """A data descriptor: it wins over the instance's own attributes."""

    def __set__(self, obj, value):
        raise AttributeError("read-only")


class Plain:
    """Hands back the function itself: the call passes no receiver."""

    def __init__(self, func):
        self.func = func

    def __get__(self, obj, objtype=None):
        return self.func


class Flaky:
    """Raises from `__get__` while `armed`."""

    armed = False

    def __get__(self, obj, objtype=None):
        if Flaky.armed:
            raise LookupError("no method today")
        return obj.fallback


def scaled(self, x):
    return self.k * x


def added(self, x, y=1):
    return self.k + x + y


class Thing:
    scale = Method(scaled)
    add = DataMethod(added)
    free = Plain(lambda x: x + 100)
    flaky = Flaky()

    def __init__(self, k):
        self.k = k

    def fallback(self, x):
        return -x


class Other:
    scale = Method(lambda self, x: ("other", x))
    add = Method(lambda self, x, y=2: ("other", x + y))


def fused_scale(o, n):
    t = 0
    for i in range(n):
        t += o.scale(i)
    return t


def split_scale(o, n):
    t = 0
    for i in range(n):
        f = o.scale
        t += f(i)
    return t


def fused_add(o, n):
    t = 0
    for i in range(n):
        t += o.add(i) + o.add(i, 3)
    return t


def fused_free(o, n):
    t = 0
    for i in range(n):
        t += o.free(i)
    return t


def fused_any(o, x):
    return o.scale(x)


def fused_flaky(o, x):
    return o.flaky(x)


class Results(unittest.TestCase):
    def test_fused_matches_split(self):
        o = Thing(3)
        for _ in range(3):
            self.assertEqual(fused_scale(o, N), 3 * sum(range(N)))
            self.assertEqual(split_scale(o, N), 3 * sum(range(N)))
            self.assertEqual(fused_add(o, N), 2 * (3 * N + sum(range(N))) + 4 * N)
            self.assertEqual(fused_free(o, N), sum(range(N)) + 100 * N)

    def test_instance_shadows_only_the_non_data_descriptor(self):
        o = Thing(2)
        self.assertEqual(fused_scale(o, N), 2 * sum(range(N)))
        self.assertEqual(fused_add(o, N), 2 * (2 * N + sum(range(N))) + 4 * N)
        o.scale = lambda x: 1
        o.__dict__["add"] = lambda x, y=0: 0
        self.assertEqual(fused_scale(o, N), N)
        self.assertEqual(fused_add(o, N), 2 * (2 * N + sum(range(N))) + 4 * N)
        del o.scale
        self.assertEqual(fused_scale(o, N), 2 * sum(range(N)))
        # Another instance was never shadowed.
        self.assertEqual(fused_scale(Thing(5), N), 5 * sum(range(N)))

    def test_class_changes(self):
        class Local:
            m = Method(lambda self, x: x + 1)

        def run(o, n):
            t = 0
            for i in range(n):
                t += o.m(i)
            return t

        o = Local()
        self.assertEqual(run(o, N), sum(range(N)) + N)
        Local.m = Method(lambda self, x: x + 2)
        self.assertEqual(run(o, N), sum(range(N)) + 2 * N)
        Local.m = lambda self, x: x + 3
        self.assertEqual(run(o, N), sum(range(N)) + 3 * N)
        Local.m = staticmethod(lambda x: x + 4)
        self.assertEqual(run(o, N), sum(range(N)) + 4 * N)
        Local.m = DataMethod(lambda self, x: x + 5)
        self.assertEqual(run(o, N), sum(range(N)) + 5 * N)
        del Local.m
        with self.assertRaises(AttributeError):
            run(o, 1)

    def test_receivers_of_several_classes(self):
        things = [Thing(2), Other(), Thing(7), Other()]
        for i in range(N):
            for o in things:
                got = fused_any(o, i)
                if type(o) is Thing:
                    self.assertEqual(got, o.k * i)
                else:
                    self.assertEqual(got, ("other", i))

    def test_get_that_raises(self):
        o = Thing(1)
        for i in range(N):
            self.assertEqual(fused_flaky(o, i), -i)
        Flaky.armed = True
        try:
            for i in range(50):
                with self.assertRaises(LookupError):
                    fused_flaky(o, i)

            def guarded(o, n):
                caught = 0
                for i in range(n):
                    try:
                        o.flaky(i)
                    except LookupError:
                        caught += 1
                return caught

            self.assertEqual(guarded(o, N), N)
            Flaky.armed = False
            self.assertEqual(guarded(o, N), 0)
        finally:
            Flaky.armed = False
        self.assertEqual(fused_flaky(o, 4), -4)

    def test_class_with_getattr_hook(self):
        class Hooked:
            m = Method(lambda self, x: x * 2)

            def __getattr__(self, name):
                return lambda x: ("hook", name, x)

        def run(o, i):
            return o.m(i), o.missing(i)

        o = Hooked()
        for i in range(N):
            self.assertEqual(run(o, i), (2 * i, ("hook", "missing", i)))

    def test_nested_descriptor_calls(self):
        class Chain:
            inner = Method(lambda self, x: x + 1)
            outer = Method(lambda self, x: self.inner(x) * 2)

        def run(o, n):
            t = 0
            for i in range(n):
                t += o.outer(i)
            return t

        self.assertEqual(run(Chain(), N), 2 * (sum(range(N)) + N))


log = []


class Noisy:
    m = Method(lambda self, tag: log.append(("call", tag)))

    def __init__(self, tag):
        self.tag = tag

    def __del__(self):
        log.append(("del", self.tag))


class NoisyGet:
    """`__get__` holds a local of its own with a finalizer."""

    def __get__(self, obj, objtype=None):
        local = Noisy("local")
        log.append(("get", local.tag))
        return obj.plain


class Holder:
    m = NoisyGet()

    def plain(self, tag):
        log.append(("plain", tag))


def temp_receiver(n):
    bad = 0
    for i in range(n):
        del log[:]
        Noisy(i).m(i)
        log.append(("after", i))
        if log != [("call", i), ("del", i), ("after", i)]:
            bad += 1
    return bad


def getter_local(o, n):
    bad = 0
    for i in range(n):
        del log[:]
        o.m(i)
        log.append(("after", i))
        if log != [("get", "local"), ("del", "local"), ("plain", i), ("after", i)]:
            bad += 1
    return bad


class Finalizers(unittest.TestCase):
    def test_temporary_receiver_dies_with_the_call(self):
        self.assertEqual(temp_receiver(N), 0)

    def test_getter_local_dies_before_the_call(self):
        self.assertEqual(getter_local(Holder(), N), 0)
        del log[:]


if __name__ == "__main__":
    unittest.main()
