"""Attributes that are deleted and assigned again, and instances of many.

An attribute that comes back goes to the end of ``__dict__``'s order,
wherever its value lies, and code compiled for the class's usual instances
reads and calls right through deletions.
"""
import copy
import pickle
import random
import sys
import unittest


def many(count, name="Many"):
    lines = ["class %s:" % name, "    def __init__(self):"]
    lines += ["        self.a%d = %d" % (i, i) for i in range(count)]
    lines += [
        "    def first(self):",
        "        return self.a1",
        "    def last(self):",
        "        return self.a%d" % (count - 1),
        "    @property",
        "    def both(self):",
        "        return self.a1 + self.a%d" % (count - 1),
        "    def bump(self):",
        "        self.a%d += 1" % (count - 2),
    ]
    scope = {"__name__": __name__}
    exec("\n".join(lines), scope)
    return scope[name]


Many = many(12)
Lots = many(140, "Lots")


class Analyzer:
    """Sets and deletes what belongs to one file, as checkers do."""

    def __init__(self):
        self.scopes = [0]
        self.options = None
        self.kind = "module"
        self.patches = None
        self.names = {}
        self.depth = 0
        self.node = None

    def in_function(self):
        return self.scopes[-1] == 1

    @property
    def where(self):
        return self.kind

    def file(self, k, work):
        self.patches = [k]
        self.options = {"k": k}
        self.node = k
        total = 0
        for i in range(work):
            self.scopes.append(i & 1)
            total += self.in_function() + len(self.where)
            total += self.options["k"] + self.patches[0]
            self.scopes.pop()
            self.depth += 1
        del self.options
        del self.patches
        del self.node
        return total


class Order(unittest.TestCase):
    def test_every_mix_against_a_dict(self):
        rng = random.Random(7)
        for count in (1, 2, 5, 12, 31, 66, 140):
            cls = many(count) if count > 2 else None
            for turn in range(60):
                if cls is None:
                    obj = type("T", (), {})()
                    for i in range(count):
                        setattr(obj, "a%d" % i, i)
                else:
                    obj = cls()
                model = {"a%d" % i: i for i in range(count)}
                fresh = 0
                for step in range(rng.randrange(1, 40)):
                    op = rng.randrange(8)
                    key = "a%d" % rng.randrange(count)
                    if op < 3:
                        if key in model:
                            delattr(obj, key)
                            del model[key]
                        else:
                            with self.assertRaises(AttributeError):
                                delattr(obj, key)
                    elif op < 6:
                        setattr(obj, key, step)
                        model[key] = step
                    elif op == 6:
                        key = "b%d" % fresh
                        fresh += turn % 3 == 0
                        setattr(obj, key, step)
                        model[key] = step
                    else:
                        want = model.get(key, "none")
                        self.assertEqual(getattr(obj, key, "none"), want)
                if turn % 3 == 1:
                    twin = copy.copy(obj)
                    self.assertEqual(list(vars(twin).items()),
                                     list(model.items()))
                for key in list(model) + ["a0", "b0", "zz"]:
                    self.assertEqual(hasattr(obj, key), key in model)
                self.assertEqual(list(vars(obj).items()),
                                 list(model.items()))

    def test_one_goes_last(self):
        for victim in range(12):
            obj = Many()
            name = "a%d" % victim
            delattr(obj, name)
            setattr(obj, name, "back")
            want = [k for k in vars(Many()) if k != name] + [name]
            self.assertEqual(list(obj.__dict__), want)

    def test_names_set_after_one_that_came_back(self):
        obj = Many()
        del obj.a3
        obj.a3 = "x"
        obj.more = 1
        del obj.a3
        obj.last_one = 2
        obj.a3 = "y"
        del obj.a0
        obj.a0 = "z"
        names = ["a%d" % i for i in range(12) if i not in (0, 3)]
        self.assertEqual(list(vars(obj)),
                         names + ["more", "last_one", "a3", "a0"])

    def test_all_of_them_twice(self):
        obj = Many()
        for _ in range(2):
            for i in range(12):
                name = "a%d" % i
                value = getattr(obj, name)
                delattr(obj, name)
                setattr(obj, name, value)
        self.assertEqual(list(vars(obj).items()), list(vars(Many()).items()))
        for i in reversed(range(12)):
            delattr(obj, "a%d" % i)
        self.assertEqual(vars(obj), {})

    def test_copies_and_pickles(self):
        obj = Many()
        del obj.a5
        obj.a5 = [5]
        names = [n for n in vars(Many()) if n != "a5"] + ["a5"]
        for twin in (copy.copy(obj), copy.deepcopy(obj)):
            self.assertEqual(list(vars(twin)), names)
            self.assertEqual(twin.a5, [5])
        sys.modules[__name__].Many = Many
        for protocol in range(pickle.HIGHEST_PROTOCOL + 1):
            obj = Many()
            del obj.a5
            obj.a5 = [5]
            twin = pickle.loads(pickle.dumps(obj, protocol))
            self.assertEqual(list(vars(twin)), names)

    def test_values_die_once(self):
        gone = []

        class Loud:
            def __init__(self, name):
                self.name = name

            def __del__(self):
                gone.append(self.name)

        for turn in range(200):
            obj = Many()
            obj.a2 = Loud("old")
            del obj.a2
            self.assertEqual(gone, ["old"])
            obj.a2 = Loud("new")
            obj.a7 = Loud("seven")
            del obj
            self.assertEqual(sorted(gone), ["new", "old", "seven"])
            gone.clear()


class Compiled(unittest.TestCase):
    def test_an_analyzer(self):
        a = Analyzer()
        want = [200 * (6 + 2 * k) + 100 for k in range(60)]
        self.assertEqual([a.file(k, 200) for k in range(60)], want)
        self.assertEqual(a.depth, 12000)
        self.assertEqual(list(vars(a)), ["scopes", "kind", "names", "depth"])

    def test_reads_around_a_deletion(self):
        obj = Many()
        seen = []
        for i in range(20000):
            if i % 4000 == 3999:
                del obj.a1
                with self.assertRaises(AttributeError):
                    obj.first()
                with self.assertRaises(AttributeError):
                    obj.both
                seen.append(obj.last())
                obj.a1 = i
            obj.bump()
            self.assertEqual(obj.both - obj.first(), 11)
        self.assertEqual(seen, [11] * 5)
        self.assertEqual(obj.a10, 20010)
        self.assertEqual(list(vars(obj))[-1], "a1")

    def test_instances_of_many(self):
        objs = [Lots() for _ in range(40)]
        total = 0
        for i in range(20000):
            obj = objs[i % 40]
            obj.bump()
            total += obj.both + obj.last() - obj.a77
        self.assertEqual(total, 20000 * (1 + 139 + 139 - 77))
        self.assertEqual(objs[3].a138, 138 + 500)
        self.assertEqual(list(vars(objs[0])), ["a%d" % i for i in range(140)])

    def test_more_than_fit(self):
        cls = many(300)
        obj = cls()
        for i in range(3000):
            obj.bump()
        self.assertEqual(obj.both, 300)
        self.assertEqual(obj.a298, 3298)
        del obj.a7
        obj.a7 = 0
        self.assertEqual(list(vars(obj))[-2:], ["a299", "a7"])
        obj = cls.__new__(cls)
        for i in range(300):
            setattr(obj, "a%d" % i, -i)
        self.assertEqual(obj.last(), -299)
        self.assertEqual(obj.both, -300)


if __name__ == "__main__":
    unittest.main()
