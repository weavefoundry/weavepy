"""Property reads on classes that define `__getattr__`, and getters with defaults.

A class's `__getattr__` answers an `AttributeError` a property's getter
raises, so such a read can't simply run the getter as any other call: the
hook must see the error. A getter may also take defaults beside its
receiver (`def _get(self, name=name)`, the spelling `unittest.mock` uses
for its delegating properties). Each case runs hot and must agree with
CPython, across changes to the class and the property while the site is
warm.
"""

import unittest

N = 400


def helper(w):
    return ("helped", w)


class Plain:
    def __init__(self):
        self._v = 1
        self._w = None

    @property
    def leaf(self):
        return self._v

    @property
    def branchy(self):
        w = self._w
        if w is None:
            return self._v
        return helper(w)

    @property
    def raising(self):
        if self._w is None:
            raise AttributeError("from the getter")
        return self._w

    @property
    def other_error(self):
        if self._w is None:
            raise KeyError("getter")
        return self._w

    @property
    def nested_miss(self):
        return self.no_such_name


class Hooked(Plain):
    def __getattr__(self, name):
        if name.startswith("no_such"):
            raise AttributeError(name)
        return ("hook", name)


class HookedReal(Hooked):
    def __init__(self):
        d = self.__dict__
        d["_v"] = 1
        d["_w"] = None


def delegating(name):
    attr = "_d_" + name

    def _get(self, name=name, attr=attr):
        sig = self._delegate
        if sig is None:
            return getattr(self, attr)
        return getattr(sig, name)

    def _set(self, value, name=name, attr=attr):
        sig = self._delegate
        if sig is None:
            self.__dict__[attr] = value
        else:
            setattr(sig, name, value)

    return property(_get, _set)


class Delegating:
    def __init__(self, delegate=None):
        self.__dict__["_delegate"] = delegate
        self.__dict__["_d_count"] = 0
        self.__dict__["_d_called"] = False

    count = delegating("count")
    called = delegating("called")


class HookedDelegating(Delegating):
    def __getattr__(self, name):
        return ("hook", name)


class GetAttrHookPropertyTests(unittest.TestCase):
    def test_leaf_and_branchy_getters(self):
        def run(cls):
            o = cls()
            out = set()
            for i in range(N):
                if i == N // 2:
                    o._w = 7
                out.add((o.leaf, o.branchy))
            return out

        want = {(1, 1), (1, ("helped", 7))}
        self.assertEqual(run(Plain), want)
        self.assertEqual(run(Hooked), want)
        self.assertEqual(run(HookedReal), want)

    def test_getter_attribute_error_reaches_the_hook(self):
        def run(cls):
            o = cls()
            out = []
            for i in range(N):
                if i == N // 2:
                    o._w = 5
                out.append(o.raising)
            return out[0], out[-1], len(set(out))

        self.assertEqual(run(Hooked), (("hook", "raising"), 5, 2))
        self.assertEqual(run(HookedReal), (("hook", "raising"), 5, 2))

        def plain():
            o = Plain()
            seen = set()
            for i in range(N):
                try:
                    o.raising
                except AttributeError as e:
                    seen.add(str(e))
            return seen

        self.assertEqual(plain(), {"from the getter"})

    def test_other_errors_pass_the_hook(self):
        def run():
            o = Hooked()
            seen = set()
            for i in range(N):
                try:
                    seen.add(o.other_error)
                except KeyError as e:
                    seen.add(e.args[0])
                if i == N - 5:
                    o._w = "set"
            return seen

        self.assertEqual(run(), {"getter", "set"})

    def test_miss_inside_the_getter(self):
        # The inner read's hook raises, which the outer read's hook answers.
        def run():
            o = Hooked()
            return {o.nested_miss for i in range(N)}

        self.assertEqual(run(), {("hook", "nested_miss")})

    def test_hook_added_and_removed(self):
        class Local(Plain):
            pass

        def run():
            o = Local()
            out = []
            for i in range(N):
                if i == N // 3:
                    Local.__getattr__ = lambda self, name: ("late", name)
                if i == 2 * N // 3:
                    del Local.__getattr__
                try:
                    out.append((o.leaf, o.raising))
                except AttributeError:
                    out.append((o.leaf, "error"))
            return out[0], out[N // 3], out[-1], len(set(out))

        self.assertEqual(
            run(), ((1, "error"), (1, ("late", "raising")), (1, "error"), 2)
        )

    def test_property_replaced_while_warm(self):
        class Local(Hooked):
            pass

        def run():
            o = Local()
            out = []
            for i in range(N):
                if i == N // 2:
                    Local.leaf = property(lambda self: "replaced")
                if i == N - 10:
                    del Local.leaf
                    Plain_leaf = Plain.leaf
                    Local.leaf = property(Plain_leaf.fget)
                out.append(o.leaf)
            return out[0], out[N // 2], out[-1], len(set(out))

        self.assertEqual(run(), (1, "replaced", 1, 2))

    def test_getattribute_takes_over(self):
        class Local(Hooked):
            pass

        def run():
            o = Local()
            out = []
            for i in range(N):
                if i == N // 2:
                    Local.__getattribute__ = lambda self, name: "all"
                out.append(o.leaf)
            del Local.__getattribute__
            out.append(o.leaf)
            return out[0], out[N // 2], out[-1]

        self.assertEqual(run(), (1, "all", 1))

    def test_instance_value_does_not_shadow(self):
        def run():
            o = HookedReal()
            o.__dict__["leaf"] = "own"
            p = Hooked()
            p.__dict__["leaf"] = "own"
            return {(o.leaf, p.leaf) for i in range(N)}

        self.assertEqual(run(), {(1, 1)})

    def test_one_site_many_classes(self):
        class Sub(Hooked):
            @property
            def leaf(self):
                return "sub"

        class NoProp:
            leaf = "class value"

        class OnlyHook:
            def __getattr__(self, name):
                return "hooked " + name

        def run():
            objs = [Plain(), Hooked(), HookedReal(), Sub(), NoProp(), OnlyHook()]
            out = []
            for i in range(N):
                out.append(objs[i % 6].leaf)
            return out[:6], len(set(out))

        self.assertEqual(run(), ([1, 1, 1, "sub", "class value", "hooked leaf"], 4))

    def test_in_a_generator(self):
        def gen(objs):
            for o in objs:
                yield o.leaf
                yield o.raising

        def run():
            objs = [Hooked(), HookedReal()] * 50
            return set(gen(objs))

        self.assertEqual(run(), {1, ("hook", "raising")})

    def test_recursion_through_the_hook(self):
        class Deep:
            def __init__(self, n):
                self.n = n

            @property
            def down(self):
                if self.n == 0:
                    raise AttributeError("bottom")
                return Deep(self.n - 1).down

            def __getattr__(self, name):
                return ("stopped", self.n)

        def run():
            return {Deep(5).down for i in range(N // 4)}

        self.assertEqual(run(), {("stopped", 0)})


class GetterDefaultsTests(unittest.TestCase):
    def test_delegating_read_and_write(self):
        def run(cls):
            o = cls()
            total = 0
            for i in range(N):
                o.count += 1
                o.called = True
                total += o.count
            return total, o.called, o.count

        want = (N * (N + 1) // 2, True, N)
        self.assertEqual(run(Delegating), want)
        self.assertEqual(run(HookedDelegating), want)

    def test_delegate_set_while_warm(self):
        class Target:
            count = "target count"

        def run(cls):
            o = cls()
            out = []
            for i in range(N):
                if i == N // 2:
                    o.__dict__["_delegate"] = Target()
                out.append(o.count)
            return out[0], out[-1], len(set(out))

        self.assertEqual(run(Delegating), (0, "target count", 2))
        self.assertEqual(run(HookedDelegating), (0, "target count", 2))

    def test_defaults_replaced(self):
        class Local:
            def __init__(self):
                self._x = "x value"
                self._y = "y value"

            def _get(self, attr="_x"):
                return getattr(self, attr)

            x = property(_get)

        def run():
            o = Local()
            out = []
            for i in range(N):
                if i == N // 2:
                    Local._get.__defaults__ = ("_y",)
                out.append(o.x)
            return out[0], out[-1], len(set(out))

        self.assertEqual(run(), ("x value", "y value", 2))

    def test_missing_attribute_in_defaulted_getter(self):
        class Local:
            def _get(self, attr="_gone"):
                return getattr(self, attr)

            x = property(_get)

        class LocalHooked(Local):
            def __getattr__(self, name):
                return "hook:" + name

        def run():
            seen = set()
            o, h = Local(), LocalHooked()
            for i in range(N):
                try:
                    o.x
                except AttributeError as e:
                    seen.add("_gone" in str(e))
                seen.add(h.x)
            return seen

        self.assertEqual(run(), {True, "hook:_gone"})

    def test_keyword_only_and_var_getters(self):
        class Local:
            def __init__(self):
                self._x = 3

            def _kw(self, *, scale=2):
                return self._x * scale

            def _var(self, *rest, **kw):
                return (self._x, rest, kw)

            kw = property(_kw)
            var = property(_var)

        def run():
            o = Local()
            return {(o.kw, repr(o.var)) for i in range(N)}

        self.assertEqual(run(), {(6, "(3, (), {})")})


if __name__ == "__main__":
    unittest.main()
