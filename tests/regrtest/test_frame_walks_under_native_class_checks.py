"""Frame walks under a class check that a builtin's native body runs.

isinstance() of an abc class runs the class's __subclasscheck__ under
the native check; a helper it calls that looks up the stack (as
typing's protocols do to tell who is asking) must find every caller in
order, whichever way each level happens to run.
"""

import sys
import unittest
from abc import ABCMeta
from typing import Protocol, TypeVar, runtime_checkable

T = TypeVar("T")


def caller_module(depth=1, default="__main__"):
    try:
        return sys._getframemodulename(depth + 1) or default
    except AttributeError:
        pass
    return None


def asked_by_abc(depth=2):
    return caller_module(depth) in {"abc", "functools", None}


def caller_name(depth=1):
    return sys._getframe(depth + 1).f_code.co_name


def asked_by_instancecheck(depth=2):
    return caller_name(depth) in ("__instancecheck__", "nothing")


def chain_names(limit=6):
    out = []
    f = sys._getframe(1)
    while f is not None and len(out) < limit:
        out.append(f.f_code.co_name)
        f = f.f_back
    return out


SEEN = []


class ModuleMeta(ABCMeta):
    def __instancecheck__(cls, instance):
        return ABCMeta.__instancecheck__(cls, instance)

    def __subclasscheck__(cls, other):
        if not asked_by_abc():
            SEEN.append(("module", cls.__name__))
        return ABCMeta.__subclasscheck__(cls, other)


class NameMeta(ABCMeta):
    def __instancecheck__(cls, instance):
        return ABCMeta.__instancecheck__(cls, instance)

    def __subclasscheck__(cls, other):
        if not asked_by_instancecheck():
            SEEN.append(("name", cls.__name__))
        return ABCMeta.__subclasscheck__(cls, other)


class ChainMeta(ABCMeta):
    def __instancecheck__(cls, instance):
        return ABCMeta.__instancecheck__(cls, instance)

    def __subclasscheck__(cls, other):
        names = chain_names()
        if names[:3] != ["__subclasscheck__", "__instancecheck__",
                         "__instancecheck__"]:
            SEEN.append(("chain", tuple(names)))
        return ABCMeta.__subclasscheck__(cls, other)


class A:
    attr = 1


class B(A):
    pass


class Other:
    pass


def fresh(meta):
    class K(metaclass=meta):
        @classmethod
        def __subclasshook__(cls, other):
            return hasattr(other, "attr")
    return K


def protocols():
    @runtime_checkable
    class P(Protocol):
        @property
        def attr(self): ...

    @runtime_checkable
    class P1(Protocol):
        attr: int

    @runtime_checkable
    class PG(Protocol[T]):
        @property
        def attr(self): ...

    @runtime_checkable
    class PG1(Protocol[T]):
        attr: T

    @runtime_checkable
    class MethodP(Protocol):
        def attr(self): ...

    return P, P1, PG, PG1, MethodP


class Prop:
    @property
    def attr(self):
        return 42


class Descr:
    def __get__(self, obj, objtype=None):
        return 42


class WithDescr:
    attr = Descr()


class SubProp(Prop):
    pass


class SubDescr(WithDescr):
    pass


class Empty:
    pass


class ClassCheckFrames(unittest.TestCase):
    def run_meta(self, meta, reps=400):
        del SEEN[:]
        wrong = []
        for rep in range(reps):
            k = fresh(meta)
            for cls in A, B:
                if not isinstance(cls(), k):
                    wrong.append((rep, cls.__name__))
            if isinstance(Other(), k):
                wrong.append((rep, "Other"))
        self.assertEqual(wrong, [])
        self.assertEqual(SEEN[:3], [])

    def test_module_of_the_caller(self):
        self.run_meta(ModuleMeta)

    def test_name_of_the_caller(self):
        self.run_meta(NameMeta)

    def test_whole_chain(self):
        self.run_meta(ChainMeta)

    def test_all_three_interleaved(self):
        del SEEN[:]
        for rep in range(300):
            for meta in ModuleMeta, NameMeta, ChainMeta:
                k = fresh(meta)
                self.assertTrue(isinstance(A(), k))
                self.assertFalse(isinstance(Other(), k))
        self.assertEqual(SEEN[:3], [])

    def test_runtime_protocols(self):
        bad = []
        for rep in range(120):
            for proto in protocols():
                for cls in Prop, WithDescr, SubProp, SubDescr:
                    try:
                        if not isinstance(cls(), proto):
                            bad.append((rep, cls.__name__, proto.__name__))
                    except TypeError as e:
                        bad.append((rep, cls.__name__, proto.__name__,
                                    "TypeError"))
                try:
                    if isinstance(Empty(), proto):
                        bad.append((rep, "Empty", proto.__name__))
                except TypeError:
                    bad.append((rep, "Empty", proto.__name__, "TypeError"))
        self.assertEqual(bad[:4], [])

    def test_protocol_issubclass_still_refused(self):
        @runtime_checkable
        class P1(Protocol):
            attr: int

        def check():
            return issubclass(Prop, P1)

        for _ in range(200):
            with self.assertRaises(TypeError):
                check()


if __name__ == "__main__":
    unittest.main()
