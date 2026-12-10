"""`obj.__dict__ = d` makes `d` itself the instance's dict: attribute
dicts (`self.__dict__ = self`), shared-state classes, and the collector's
view of dicts that several owners hold."""

import copy
import gc
import unittest
import weakref


class AttrDict(dict):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.__dict__ = self


class Borg:
    _state = {}

    def __init__(self):
        self.__dict__ = self._state


class Plain:
    pass


class Loud:
    log = []

    def __init__(self, tag):
        self.tag = tag

    def __del__(self):
        Loud.log.append(self.tag)


def loop(f, n=300):
    out = None
    for _ in range(n):
        out = f()
    return out


class AttributeDicts(unittest.TestCase):
    def test_items_and_attributes_are_one(self):
        d = AttrDict(a=1)
        d["b"] = 2
        d.c = 3
        self.assertEqual((d.a, d.b, d["c"], sorted(d)), (1, 2, 3, ["a", "b", "c"]))
        del d.a
        del d["b"]
        self.assertEqual((sorted(d), hasattr(d, "a"), hasattr(d, "b")), (["c"], False, False))
        d.update(x=7)
        self.assertEqual(d.x, 7)
        d.clear()
        self.assertFalse(hasattr(d, "x"))
        self.assertEqual(len(d), 0)

    def test_keys_shadow_methods(self):
        d = AttrDict(keys=5, name="n")
        self.assertEqual((d["keys"], d.keys, d.name), (5, 5, "n"))
        self.assertEqual(sorted(dict.keys(d)), ["keys", "name"])
        del d["keys"]
        self.assertEqual(sorted(d.keys()), ["name"])

    def test_hot_reads_and_writes(self):
        d = AttrDict(n=0)

        def step():
            d.n += 1
            d["m"] = d.n * 2
            return d.m + d["n"]

        self.assertEqual(loop(step, 500), 1500)

    def test_many_instances(self):
        ds = [AttrDict(i=i) for i in range(50)]

        def total():
            t = 0
            for d in ds:
                d.j = d.i + 1
                t += d["j"]
            return t

        self.assertEqual(loop(total), sum(range(1, 51)))

    def test_copy_and_equality(self):
        d = AttrDict(a=[1])
        e = copy.copy(d)
        self.assertEqual((e, type(e), e["a"] is d["a"]), (d, AttrDict, True))
        f = copy.deepcopy(d)
        self.assertEqual((f, f["a"] is d["a"]), (d, False))

    def test_cycle_is_collected(self):
        d = AttrDict()
        d.me = d
        d.items_ = [d]
        ref = weakref.ref(d)
        del d
        gc.collect()
        self.assertIsNone(ref())

    def test_live_values_survive_a_dead_cycle(self):
        keep = [1, 2, 3]
        d = AttrDict(payload=keep)
        d.me = d
        ref = weakref.ref(d)
        del d
        gc.collect()
        self.assertIsNone(ref())
        self.assertEqual(keep, [1, 2, 3])

    def test_detach(self):
        d = AttrDict(a=1)
        del d.__dict__
        d.b = 2
        self.assertEqual((dict(d), d.b, hasattr(d, "a")), ({"a": 1}, 2, False))


class SharedState(unittest.TestCase):
    def test_borg(self):
        Borg._state.clear()
        x, y = Borg(), Borg()
        x.v = 5
        y.w = 6
        self.assertEqual((y.v, x.w, Borg._state), (5, 6, {"v": 5, "w": 6}))
        self.assertIs(x.__dict__, y.__dict__)
        self.assertIs(vars(x), Borg._state)
        del x
        gc.collect()
        self.assertEqual((y.v, Borg().w), (5, 6))

    def test_borg_hot(self):
        Borg._state.clear()

        def step():
            b = Borg()
            b.n = getattr(b, "n", 0) + 1
            return b.n

        self.assertEqual(loop(step, 400), 400)
        self.assertEqual(Borg._state, {"n": 400})

    def test_assigned_dict_is_the_dict(self):
        o = Plain()
        o.x = 1
        old = o.__dict__
        d = {"y": 2}
        o.__dict__ = d
        self.assertIs(o.__dict__, d)
        self.assertEqual((old, o.y, hasattr(o, "x")), ({"x": 1}, 2, False))
        d["z"] = 3
        o.w = 4
        self.assertEqual((o.z, d), (3, {"y": 2, "z": 3, "w": 4}))
        self.assertEqual(old, {"x": 1})

    def test_reads_compiled_before_the_swap(self):
        o = Plain()
        o.x = 1

        def read():
            return o.x

        def write(v):
            o.x = v

        self.assertEqual(loop(read), 1)
        loop(lambda: write(1))
        d = {"x": 99}
        o.__dict__ = d
        self.assertEqual(loop(read), 99)
        loop(lambda: write(7))
        self.assertEqual((d, loop(read)), ({"x": 7}, 7))
        d["x"] = 8
        self.assertEqual(loop(read), 8)
        del d["x"]
        with self.assertRaises(AttributeError):
            read()

    def test_two_instances_one_dict(self):
        a, b = Plain(), Plain()
        a.v = 1
        b.__dict__ = a.__dict__
        b.w = 2
        self.assertEqual((a.w, b.v, a.__dict__ is b.__dict__), (2, 1, True))
        del a
        gc.collect()
        self.assertEqual((b.v, b.w), (1, 2))

    def test_swapping_back_and_forth(self):
        o = Plain()
        d1, d2 = {"a": 1}, {"a": 2}

        def step():
            o.__dict__ = d1
            x = o.a
            o.__dict__ = d2
            return x, o.a

        self.assertEqual(loop(step, 200), (1, 2))
        self.assertIs(o.__dict__, d2)
        o.__dict__ = o.__dict__
        self.assertIs(o.__dict__, d2)

    def test_old_values_released_at_once(self):
        Loud.log.clear()
        o = Plain()
        o.keep = Loud("old")
        o.__dict__ = {"n": 1}
        self.assertEqual(Loud.log, ["old"])
        held = o.__dict__
        o.__dict__ = {}
        self.assertEqual((held, Loud.log), ({"n": 1}, ["old"]))

    def test_delete_leaves_other_holders(self):
        o = Plain()
        o.x = 1
        d = o.__dict__
        del o.__dict__
        self.assertEqual((d, o.__dict__, o.__dict__ is d), ({"x": 1}, {}, False))
        o.y = 2
        self.assertEqual((d, o.__dict__), ({"x": 1}, {"y": 2}))
        Borg._state.clear()
        b = Borg()
        b.v = 1
        del b.__dict__
        self.assertEqual((Borg._state, b.__dict__), ({"v": 1}, {}))

    def test_rejects_non_dicts(self):
        o = Plain()
        for bad in (1, None, [("a", 1)], "x"):
            with self.assertRaises(TypeError):
                o.__dict__ = bad
        self.assertEqual(o.__dict__, {})

    def test_copy_gets_its_own_dict(self):
        o = Plain()
        d = {"a": [1]}
        o.__dict__ = d
        p = copy.copy(o)
        self.assertIsNot(p.__dict__, d)
        self.assertEqual(p.__dict__, d)
        p.b = 1
        self.assertNotIn("b", d)


class SharedDictsAndTheCollector(unittest.TestCase):
    def test_cycle_through_assigned_dict(self):
        o = Plain()
        d = {}
        o.__dict__ = d
        d["me"] = o
        ref = weakref.ref(o)
        del o, d
        gc.collect()
        self.assertIsNone(ref())

    def test_dict_held_outside_keeps_everything(self):
        o = Plain()
        d = {"payload": [1, 2, 3]}
        o.__dict__ = d
        o.me = o
        ref = weakref.ref(o)
        del o
        gc.collect()
        self.assertIsNotNone(ref())
        self.assertEqual(d["payload"], [1, 2, 3])
        self.assertIs(d["me"], ref())
        del d
        gc.collect()
        self.assertIsNone(ref())

    def test_shared_between_dead_and_live(self):
        a, b = Plain(), Plain()
        a.items = [a]
        b.__dict__ = a.__dict__
        ra = weakref.ref(a)
        del a
        gc.collect()
        self.assertIsNotNone(ra())
        self.assertIs(b.items[0], ra())
        rb = weakref.ref(b)
        del b
        gc.collect()
        self.assertEqual((ra(), rb()), (None, None))

    def test_values_referenced_elsewhere_survive(self):
        for _ in range(20):
            keep = {"k": [1]}
            a, b = Plain(), Plain()
            shared = {"keep": keep, "a": a, "b": b}
            a.__dict__ = shared
            b.__dict__ = shared
            del a, b, shared
            gc.collect()
            self.assertEqual(keep, {"k": [1]})

    def test_many_borgs_and_collections(self):
        Borg._state.clear()
        for i in range(300):
            b = Borg()
            b.last = [i, b]
            if i % 50 == 0:
                gc.collect()
        self.assertEqual(Borg._state["last"][0], 299)
        Borg._state.clear()
        gc.collect()

    def test_finalizers_with_shared_dict(self):
        Loud.log.clear()

        class F(Plain):
            def __del__(self):
                Loud.log.append("F")

        d = {"v": Loud("value")}
        x, y = F(), F()
        x.__dict__ = d
        y.__dict__ = d
        del x
        self.assertEqual(Loud.log, ["F"])
        self.assertEqual(y.v.tag, "value")
        del y, d
        gc.collect()
        self.assertEqual(sorted(Loud.log), ["F", "F", "value"])


if __name__ == "__main__":
    unittest.main()
