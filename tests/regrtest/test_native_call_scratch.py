"""Keep small and larger native call buffers valid through nested calls and exits."""


def unary(value):
    return value + 4


def ternary(a, b, c):
    return a + b + c


def quotient(divisor):
    return 100 // divisor


class Counter:
    def __init__(self):
        self.value = 0

    def zero(self):
        self.value += 1
        return self.value

    def one(self):
        self.value = unary(self.value)
        return self.value

    def many(self):
        self.value = ternary(self.value, 1, 2)
        return self.value

    def divide(self, divisor):
        self.value += 1
        return quotient(divisor)

    def descend(self, depth):
        if depth == 0:
            return self.value
        return self.descend(depth - 1)


def exercise(n):
    counter = Counter()
    total = 0
    for _ in range(n):
        total += counter.zero()
        total += counter.one()
        total += counter.many()
    return total


for _ in range(40):
    assert exercise(200) == 480400

counter = Counter()
for _ in range(40):
    assert counter.divide(5) == 20
    assert counter.descend(4) == counter.value

before = counter.value
try:
    counter.divide(0)
except ZeroDivisionError:
    pass
else:
    raise AssertionError("a nested call must propagate its exception")
assert counter.value == before + 1
assert counter.divide(4) == 25
assert counter.descend(40) == counter.value

counter.value = (1 << 63) - 2
assert counter.zero() == (1 << 63) - 1
assert counter.one() == (1 << 63) + 3
assert counter.many() == (1 << 63) + 6
assert exercise(200) == 480400


def drive(counter, n):
    total = 0
    for _ in range(n):
        total += counter.zero()
        total += counter.one()
        total += counter.many()
    return total


for _ in range(40):
    assert drive(Counter(), 200) == 480400

# The methods' int lanes overflow inside the compiled loop's native calls.
counter = Counter()
counter.value = (1 << 63) - 30
expected = 0
v = counter.value
for _ in range(5):
    v += 1
    expected += v
    v += 4
    expected += v
    v += 3
    expected += v
assert drive(counter, 5) == expected
assert counter.value == v


def poke(counter, n, last):
    t = 0
    for i in range(n):
        t += counter.divide(5 if i < n - 1 else last)
    return t


for _ in range(40):
    assert poke(Counter(), 200, 5) == 4000

# A nested native callee raises: the loop's call unwinds through it.
counter = Counter()
try:
    poke(counter, 200, 0)
except ZeroDivisionError:
    pass
else:
    raise AssertionError("a nested native call must propagate its exception")
assert counter.value == 200
print("native call scratch: ok")
