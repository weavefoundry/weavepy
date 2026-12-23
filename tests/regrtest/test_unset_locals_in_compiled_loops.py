"""A local that a compiled loop may assign, but didn't, stays unbound.

Compiled code keeps a number in a register, where every bit pattern is some
number, so that the local was never assigned has to be known apart from its
value."""


def last_int(n, assign):
    total = 0
    for i in range(n):
        total += i
        if assign:
            seen = i
    try:
        return repr(seen)
    except UnboundLocalError as error:
        return "unbound: " + error.name if error.name else "unbound"


def names(n, assign, stop):
    total = 0
    for i in range(n):
        total += i
        if assign:
            half = i * 0.5
        if i == stop:
            return sorted(locals())
    return sorted(locals())


def last_list(rows, assign):
    total = 0
    for row in rows:
        for j in range(400):
            total += j
        if assign:
            kept = row
            total += kept[0]
    try:
        return len(kept)
    except UnboundLocalError:
        return "unbound"


def flag_bound(n, look):
    total = 0
    for i in range(n):
        total += i
        if total < 0:
            flag = i == 3
    else:
        if look:
            return "flag" in locals()
    return "flag" in dir()


def deleted(n, drop):
    total = 0
    seen = 1
    for i in range(n):
        total += i
        if drop and i == n - 1:
            del seen
            break
        seen = i
    try:
        return seen
    except UnboundLocalError:
        return "unbound"


def read_in_loop(n, start):
    total = 0
    for i in range(n):
        if i >= start:
            seen = i
        if i >= n - 2:
            total += seen
    return total


for _ in range(4):
    assert last_int(9000, True) == "8999"
    assert last_int(9000, False).startswith("unbound")
    assert last_int(0, True).startswith("unbound")
    bound = ["assign", "half", "i", "n", "stop", "total"]
    unbound = ["assign", "i", "n", "stop", "total"]
    assert names(9000, True, 8000) == bound
    assert names(9000, False, 8000) == unbound
    assert names(9000, False, -1) == unbound
    assert last_list([[1]] * 40, True) == 1
    assert last_list([[1]] * 40, False) == "unbound"
    assert flag_bound(9000, True) is False
    assert flag_bound(9000, False) is False
    assert deleted(9000, True) == "unbound"
    assert deleted(9000, False) == 8999
    assert read_in_loop(9000, 0) == 8998 + 8999
    try:
        read_in_loop(9000, 8999)
    except UnboundLocalError:
        pass
    else:
        raise AssertionError("an unset local was read")

print("unset locals in compiled loops: ok")
