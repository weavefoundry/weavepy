"""A temporary that dies at a condition (`assert make() is not None`,
`if [obj]:`, `if x in [obj]:`) is finalized before the next statement
runs, warm or cold, as its last reference goes with the test."""


class Dropped:
    log = []

    def __init__(self, n):
        self.n = n

    def __del__(self):
        Dropped.log.append(self.n)


def fwd(f, *a, **k):
    return f(*a, **k)


def is_not_none(i):
    assert Dropped(i) is not None
    return list(Dropped.log)


def is_none(i):
    if Dropped(i) is None:
        return None
    return list(Dropped.log)


def truth_of_list(i):
    assert [Dropped(i)]
    return list(Dropped.log)


def truth_of_dict(i):
    if {1: Dropped(i)}:
        return list(Dropped.log)
    return None


def truth_of_tuple(i):
    if (Dropped(i), 1):
        return list(Dropped.log)
    return None


def truth_of_instance(i):
    if Dropped(i):
        return list(Dropped.log)
    return None


def identity(i):
    if Dropped(i) is Dropped:
        return None
    return list(Dropped.log)


def membership(i):
    if i in [Dropped(i), i]:
        return list(Dropped.log)
    return None


def call_result(i):
    assert fwd(dict, a=Dropped(i)) is not None
    return list(Dropped.log)


def call_truth(i):
    assert fwd(list, [Dropped(i)])
    return list(Dropped.log)


def bool_store(i):
    x = [Dropped(i)] is not None
    return list(Dropped.log), x


CASES = (
    is_not_none,
    is_none,
    truth_of_list,
    truth_of_dict,
    truth_of_tuple,
    truth_of_instance,
    identity,
    membership,
    call_result,
    call_truth,
)

# Past the JITs' thresholds, so later rounds run compiled code.
for i in range(1, 3000):
    for case in CASES:
        del Dropped.log[:]
        assert case(i) == [i], (case.__name__, i, Dropped.log)
    del Dropped.log[:]
    assert bool_store(i) == ([i], True), (i, Dropped.log)
print("ok")
