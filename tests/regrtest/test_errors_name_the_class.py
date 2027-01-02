"""Errors about an argument name its class, not just 'object'."""

import unittest


class Plain:
    pass


X = Plain()

CASES = [
    (lambda: abs(X), "bad operand type for abs(): 'Plain'"),
    (lambda: int(X), "int() argument must be a string, a bytes-like object "
                     "or a real number, not 'Plain'"),
    (lambda: float(X), "float() argument must be a string or a real number, "
                       "not 'Plain'"),
    (lambda: round(X), "type Plain doesn't define __round__ method"),
    (lambda: round(None), "type NoneType doesn't define __round__ method"),
    (lambda: reversed(X), "'Plain' object is not reversible"),
    (lambda: chr(X), "'Plain' object cannot be interpreted as an integer"),
    (lambda: ord(X), "ord() expected string of length 1, but Plain found"),
    (lambda: bytes(X), "cannot convert 'Plain' object to bytes"),
    (lambda: bytearray(X), "cannot convert 'Plain' object to bytearray"),
    (lambda: bytes("a", X),
     "bytes() argument 'encoding' must be str, not Plain"),
    (lambda: format(1, X), "format() argument 2 must be str, not Plain"),
    (lambda: open(X), "expected str, bytes or os.PathLike object, "
                      "not Plain"),
    (lambda: [1][X], "list indices must be integers or slices, not Plain"),
    (lambda: "".join([X]), "sequence item 0: expected str instance, "
                           "Plain found"),
    (lambda: [].extend(X), "'Plain' object is not iterable"),
    (lambda: divmod(1), "divmod expected 2 arguments, got 1"),
    (lambda: isinstance(1), "isinstance expected 2 arguments, got 1"),
    (lambda: issubclass(int), "issubclass expected 2 arguments, got 1"),
]


class NameTests(unittest.TestCase):
    def test_messages(self):
        for call, message in CASES:
            with self.subTest(message=message):
                with self.assertRaises(TypeError) as caught:
                    call()
                self.assertEqual(str(caught.exception), message)


if __name__ == "__main__":
    unittest.main()
