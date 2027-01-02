"""What only a caught exception's traceback kept alive goes when the handler
ends, not when the function that caught it returns."""

import unittest

ROUNDS = 1500
log = []


class Item:
    def __init__(self, key):
        self.key = key

    def __del__(self):
        log.append("del")

    def __lt__(self, other):
        raise KeyError(self.key)


def takes(item):
    raise KeyError(1)


def deeper(item):
    takes(0)


def quiet(a):
    try:
        takes(Item(a))
    except KeyError:
        a = 2
    log.append("after")


def logs(a):
    try:
        takes(Item(a))
    except KeyError:
        log.append("caught")
    log.append("after")


def named(a):
    try:
        takes(Item(a))
    except KeyError as e:
        log.append(e.args[0])
    log.append("after")


def operator(a):
    try:
        Item(a) < 1
    except KeyError:
        log.append("caught")
    log.append("after")


def nested(a):
    try:
        try:
            deeper(Item(a))
        finally:
            a = 1
    except KeyError as e:
        pass
    log.append("after")


def twice(a):
    for i in (1, 2):
        try:
            takes(Item(a))
        except KeyError as e:
            log.append(i)
        log.append("after")


def kept(a):
    found = None
    try:
        takes(Item(a))
    except KeyError as e:
        found = e
    log.append("after")
    found = None
    log.append("end")


class FinalizerTests(unittest.TestCase):
    def check(self, function, expected):
        for i in range(ROUNDS):
            log.clear()
            function(i)
            self.assertEqual(log, expected, i)

    def test_at_the_handler_s_end(self):
        self.check(quiet, ["del", "after"])
        self.check(logs, ["caught", "del", "after"])
        self.check(named, [1, "del", "after"])
        self.check(operator, ["caught", "del", "after"])
        self.check(nested, ["del", "after"])

    def test_in_a_loop(self):
        self.check(twice, [1, "del", "after", 2, "del", "after"])

    def test_with_the_exception(self):
        self.check(kept, ["after", "del", "end"])


if __name__ == "__main__":
    unittest.main()
