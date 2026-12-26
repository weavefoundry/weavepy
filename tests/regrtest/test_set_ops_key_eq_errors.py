"""A key whose __eq__ raises makes set and dict operations raise.

Each operation compares two keys with colliding hashes; CPython raises
the comparison's error from every one of them.
"""

import unittest


class Key:
    calls = 0

    def __init__(self, v):
        self.v = v

    def __hash__(self):
        return 7

    def __eq__(self, other):
        Key.calls += 1
        if self.v == "boom" or getattr(other, "v", None) == "boom":
            raise ValueError("boom")
        return isinstance(other, Key) and self.v == other.v


def B():
    return Key("boom")


def O():
    return Key(1)


def inplace(op):
    def run():
        s = {B()}
        if op == "|":
            s |= {O()}
        elif op == "&":
            s &= {O()}
        elif op == "-":
            s -= {O()}
        else:
            s ^= {O()}
    return run


CASES = {
    "or": lambda: {B()} | {O()},
    "and": lambda: {B()} & {O()},
    "sub": lambda: {B()} - {O()},
    "xor": lambda: {B()} ^ {O()},
    "frozenset or": lambda: frozenset({B()}) | {O()},
    "union": lambda: {B()}.union({O()}),
    "union of a list": lambda: {B()}.union([O()]),
    "intersection": lambda: {B()}.intersection({O()}),
    "intersection of a list": lambda: {B()}.intersection([O()]),
    "difference": lambda: {B()}.difference({O()}),
    "difference of a list": lambda: {B()}.difference([O()]),
    "symmetric_difference": lambda: {B()}.symmetric_difference({O()}),
    "issubset": lambda: {B()}.issubset({O()}),
    "isdisjoint": lambda: {B()}.isdisjoint({O()}),
    "update": lambda: {B()}.update({O()}),
    "intersection_update": lambda: {B()}.intersection_update({O()}),
    "difference_update": lambda: {B()}.difference_update({O()}),
    "symmetric_difference_update": lambda: {B()}.symmetric_difference_update({O()}),
    "ior": inplace("|"),
    "iand": inplace("&"),
    "isub": inplace("-"),
    "ixor": inplace("^"),
    "eq": lambda: {B()} == {O()},
    "le": lambda: {B()} <= {O()},
    "in": lambda: O() in {B()},
    "dict or": lambda: {B(): 1} | {O(): 2},
    "dict update": lambda: {B(): 1}.update({O(): 2}),
    "dict display": lambda: {**{B(): 1}, **{O(): 2}},
    "dict eq": lambda: {B(): 1} == {O(): 1},
}

ONE_CALL = {"or", "and", "sub", "union", "intersection", "difference", "eq", "le",
            "dict or", "dict display"}


class KeyEqErrors(unittest.TestCase):
    def test_each_operation_raises(self):
        for _ in range(3):
            for name, run in CASES.items():
                with self.subTest(name):
                    Key.calls = 0
                    with self.assertRaises(ValueError):
                        run()
                    if name in ONE_CALL:
                        self.assertEqual(Key.calls, 1)

    def test_error_does_not_linger(self):
        try:
            {B()} | {O()}
        except ValueError:
            pass
        s = {Key(2)}
        s.add(Key(3))
        self.assertEqual(len(s), 2)
        self.assertEqual({Key(2)} | {Key(2)}, {Key(2)})


if __name__ == "__main__":
    unittest.main()
