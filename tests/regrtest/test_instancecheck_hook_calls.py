"""isinstance() and issubclass() against class-like instances whose class
defines __instancecheck__ or __subclasscheck__ as a Python function (the
typing aliases' shape), called often enough for compiled code to call the
hook directly."""

import sys
import typing
import unittest

N = 300


class Always:
    def __instancecheck__(self, obj):
        return True

    def __subclasscheck__(self, cls):
        return True


class Never:
    def __instancecheck__(self, obj):
        return False

    def __subclasscheck__(self, cls):
        return False


class ByType:
    def __init__(self, kind):
        self.kind = kind

    def __instancecheck__(self, obj):
        return self.__subclasscheck__(type(obj))

    def __subclasscheck__(self, cls):
        return issubclass(cls, self.kind)


class Truthy:
    def __init__(self, value):
        self.value = value

    def __bool__(self):
        return self.value


class Answer:
    def __init__(self, value):
        self.value = value

    def __instancecheck__(self, obj):
        return self.value

    def __subclasscheck__(self, cls):
        return self.value


class Recorder:
    def __init__(self):
        self.seen = []

    def __instancecheck__(self, obj):
        self.seen.append(obj)
        return len(self.seen) % 2 == 0

    def __subclasscheck__(self, cls):
        self.seen.append(cls)
        return cls is int


class Raises:
    def __instancecheck__(self, obj):
        raise KeyError(obj)

    def __subclasscheck__(self, cls):
        raise ValueError(cls)


class Looks:
    def __instancecheck__(self, obj):
        return sys._getframe(1).f_code.co_name

    def __subclasscheck__(self, cls):
        return sys._getframe(1).f_code.co_name


class Deep:
    def __instancecheck__(self, obj):
        return isinstance(obj, self)


class Static:
    @staticmethod
    def __instancecheck__(obj):
        return obj == 1


class NoMeta(type):
    calls = []

    def __instancecheck__(cls, obj):
        NoMeta.calls.append(obj)
        return False

    def __subclasscheck__(cls, sub):
        NoMeta.calls.append(sub)
        return sub is bool


class Plain(metaclass=NoMeta):
    pass


class RaisingMeta(type):
    def __instancecheck__(cls, obj):
        raise LookupError(obj)


class Guarded(metaclass=RaisingMeta):
    pass


@typing.runtime_checkable
class Closable(typing.Protocol):
    def close(self): ...


class HasClose:
    def close(self):
        pass


def check(obj, spec):
    return isinstance(obj, spec)


def subcheck(cls, spec):
    return issubclass(cls, spec)


def loop_check(obj, spec):
    out = []
    for _ in range(N):
        out.append(isinstance(obj, spec))
    return out


def loop_subcheck(cls, spec):
    out = []
    for _ in range(N):
        out.append(issubclass(cls, spec))
    return out


class HookCallTests(unittest.TestCase):
    def test_plain_answers(self):
        a, n = Always(), Never()
        self.assertEqual(loop_check(3, a), [True] * N)
        self.assertEqual(loop_check(3, n), [False] * N)
        self.assertEqual(loop_subcheck(int, a), [True] * N)
        self.assertEqual(loop_subcheck(int, n), [False] * N)
        for _ in range(N):
            self.assertIs(check("x", a), True)
            self.assertIs(subcheck(str, n), False)

    def test_nested_hooks(self):
        ints, strs = ByType(int), ByType(str)
        self.assertEqual(loop_check(3, ints), [True] * N)
        self.assertEqual(loop_check(3, strs), [False] * N)
        self.assertEqual(loop_subcheck(bool, ints), [True] * N)
        self.assertEqual(loop_subcheck(bytes, strs), [False] * N)

    def test_answer_truth(self):
        cases = [
            (1, True),
            (0, False),
            (None, False),
            ("", False),
            ("x", True),
            ([], False),
            ([0], True),
            (Truthy(True), True),
            (Truthy(False), False),
        ]
        for value, expected in cases:
            spec = Answer(value)
            for _ in range(N):
                self.assertIs(check(3, spec), expected, value)
                self.assertIs(subcheck(int, spec), expected, value)

    def test_hook_runs_once_per_call(self):
        r = Recorder()
        got = loop_check("a", r)
        self.assertEqual(len(r.seen), N)
        self.assertEqual(got, [i % 2 == 1 for i in range(N)])
        r = Recorder()
        got = [subcheck(c, r) for c in [int, str] * (N // 2)]
        self.assertEqual(r.seen, [int, str] * (N // 2))
        self.assertEqual(got, [True, False] * (N // 2))

    def test_hook_raises(self):
        r = Raises()
        for i in range(N):
            try:
                check(i, r)
            except KeyError as e:
                self.assertEqual(e.args, (i,))
                tb = e.__traceback__
            else:
                self.fail("no KeyError")
            names = []
            while tb is not None:
                names.append(tb.tb_frame.f_code.co_name)
                tb = tb.tb_next
            self.assertEqual(names[-2:], ["check", "__instancecheck__"])
            with self.assertRaises(ValueError):
                subcheck(int, r)

    def test_hook_sees_its_caller(self):
        spec = Looks()
        for _ in range(N):
            self.assertIs(check(3, spec), True)
            self.assertIs(subcheck(int, spec), True)

        def named_caller():
            return [isinstance(3, spec) for _ in range(3)]

        self.assertEqual(named_caller(), [True] * 3)

    def test_recursion(self):
        d = Deep()
        for _ in range(3):
            with self.assertRaises(RecursionError):
                check(3, d)
        self.assertIs(check(3, Always()), True)

    def test_static_hook(self):
        s = Static()
        for _ in range(N):
            self.assertIs(check(1, s), True)
            self.assertIs(check(2, s), False)

    def test_hook_replaced(self):
        class Spec:
            def __instancecheck__(self, obj):
                return True

        spec = Spec()
        self.assertEqual(loop_check(3, spec), [True] * N)
        Spec.__instancecheck__ = lambda self, obj: False
        self.assertEqual(loop_check(3, spec), [False] * N)
        del Spec.__instancecheck__
        with self.assertRaises(TypeError):
            check(3, spec)

    def test_tuple_of_specs(self):
        spec = (Never(), ByType(int))
        for _ in range(N):
            self.assertIs(check(3, spec), True)
            self.assertIs(check("3", spec), False)
            self.assertIs(subcheck(bool, spec), True)

    def test_metaclass_hooks(self):
        NoMeta.calls.clear()
        self.assertEqual(loop_check(3, Plain), [False] * N)
        self.assertEqual(NoMeta.calls, [3] * N)
        NoMeta.calls.clear()
        p = Plain()
        # An object of exactly the class never asks the hook.
        self.assertEqual(loop_check(p, Plain), [True] * N)
        self.assertEqual(NoMeta.calls, [])
        self.assertEqual(loop_subcheck(bool, Plain), [True] * N)
        self.assertEqual(loop_subcheck(int, Plain), [False] * N)
        self.assertEqual(len(NoMeta.calls), 2 * N)
        for i in range(N):
            try:
                check(i, Guarded)
            except LookupError as e:
                self.assertEqual(e.args, (i,))
            else:
                self.fail("no LookupError")
        self.assertIs(check(Guarded(), Guarded), True)

    def test_protocols(self):
        h = HasClose()
        for _ in range(N):
            self.assertIs(check(h, Closable), True)
            self.assertIs(check(3, Closable), False)
            self.assertIs(isinstance(open, Closable), False)

    def test_typing_aliases(self):
        for _ in range(N):
            self.assertIs(isinstance(3, typing.Hashable), True)
            self.assertIs(isinstance([], typing.Hashable), False)
            self.assertIs(isinstance([], typing.List), True)
            self.assertIs(isinstance({}, typing.Dict), True)
            self.assertIs(isinstance((), typing.Sequence), True)
            self.assertIs(issubclass(int, typing.Hashable), True)
            self.assertIs(issubclass(list, typing.Hashable), False)
            self.assertIs(issubclass(dict, typing.Mapping), True)
        with self.assertRaises(TypeError):
            isinstance([], typing.List[int])


if __name__ == "__main__":
    unittest.main()
