"""Properties that compute their value once, and functions with assertions.

Compiled code runs the usual path of such a getter where it's read, and
leaves for the rest of it only when it gets there: the value has to be
computed the first time, and whenever it has gone again.
"""
import sys
import traceback
import unittest


class Once:
    __slots__ = ("_value", "made", "fail")

    def __init__(self):
        self._value = None
        self.made = 0
        self.fail = False

    @property
    def value(self):
        if self._value is None:
            self.made += 1
            if self.fail:
                raise LookupError("no value")
            self._value = [i * i for i in range(3)]
        return self._value


class Guarded:
    """A long way round that hardly anything takes."""

    def __init__(self, node):
        self.stale = False
        self.cross = None
        self.raw = b""
        self._node = node
        self.log = []

    @property
    def node(self):
        if self.stale:
            log = self.log
            assert log is not None
            if self.cross is not None:
                log.append(("cross", self.cross))
                for part in self.cross.split("."):
                    log.append(part)
                self.cross = None
            else:
                try:
                    self._node = int(self.raw or "x")
                except ValueError as e:
                    log.append(str(e)[:7])
                    self._node = -1
                finally:
                    self.raw = b""
                node = self._node
                assert node is not None
                with memoryview(b"ab") as view:
                    log.append(len(view))
                log.append({k: v for k, v in zip("ab", range(2))})
            self.stale = False
        return self._node

    @property
    def text(self):
        if self.node is not None:
            return str(self.node)
        else:
            return None


class Computed:
    """Computed at every read: the site has to give up, not go wrong."""

    def __init__(self):
        self.ready = False
        self.reads = 0

    @property
    def value(self):
        if self.ready:
            return None
        self.reads += 1
        return sum([k for k in range(3)])


def check_text(x):
    assert isinstance(x, str)
    return x


def check_some(x):
    assert x is not None, "nothing there"
    return x


def check_pair(x, y):
    assert x == y
    assert x != 7, f"seven {y}"
    return x


class ComputedOnce(unittest.TestCase):
    def test_once_each(self):
        made = total = 0
        for i in range(3000):
            o = Once()
            for _ in range(5):
                total += o.value[2]
            made += o.made
        self.assertEqual((made, total), (3000, 3000 * 5 * 4))

    def test_one_object_read_often(self):
        o = Once()
        got = None
        for i in range(20000):
            got = o.value
            if i % 5000 == 4999:
                self.assertEqual(got, [0, 1, 4])
                o._value = None
        self.assertEqual(o.made, 4)
        self.assertEqual(got, [0, 1, 4])

    def test_a_raise_while_computing(self):
        o = Once()
        raised = 0
        for i in range(20000):
            if i % 2500 == 2499:
                o._value = None
                o.fail = True
            try:
                v = o.value
            except LookupError as e:
                raised += 1
                names = [f.name for f in traceback.extract_tb(e.__traceback__)]
                self.assertEqual(
                    names, ["test_a_raise_while_computing", "value"]
                )
                self.assertEqual(e.args, ("no value",))
                o.fail = False
            else:
                self.assertEqual(v, [0, 1, 4])
        self.assertEqual((raised, o.made), (8, 16))

    def test_an_unset_slot(self):
        o = Once()
        seen = 0
        for i in range(20000):
            if i == 15000:
                del o._value
            try:
                o.value
            except AttributeError as e:
                self.assertIn("_value", str(e))
                seen += 1
                o._value = None
        self.assertEqual((seen, o.made), (1, 2))

    def test_the_long_way_round(self):
        g = Guarded(5)
        total = 0
        for i in range(20000):
            total += g.node
            if i % 4000 == 3999:
                g.stale = True
                if i % 8000 == 3999:
                    g.cross = "a.b"
                elif i < 9000:
                    g.raw = b"9"
        self.assertEqual(
            g.log,
            [
                ("cross", "a.b"),
                "a",
                "b",
                2,
                {"a": 0, "b": 1},
                ("cross", "a.b"),
                "a",
                "b",
                "invalid",
                2,
                {"a": 0, "b": 1},
            ],
        )
        self.assertEqual(total, 5 * 8000 + 9 * 8000 - 1 * 4000)

    def test_a_getter_in_a_getter(self):
        g = Guarded(5)
        out = set()
        for i in range(20000):
            if i == 12000:
                g.stale, g.cross = True, "z"
            if i == 16000:
                g._node = None
            out.add(g.text)
        self.assertEqual(out, {"5", None})
        self.assertEqual(g.log, [("cross", "z"), "z"])

    def test_computed_at_every_read(self):
        c = Computed()
        total = 0
        for i in range(20000):
            total += c.value
        self.assertEqual((total, c.reads), (60000, 20000))
        c.ready = True
        self.assertEqual([c.value for _ in range(300)], [None] * 300)
        self.assertEqual(c.reads, 20000)

    def test_the_frame_that_computes(self):
        class Looks:
            def __init__(self):
                self._it = None

            @property
            def it(self):
                if self._it is None:
                    names = []
                    f = sys._getframe()
                    for _ in range(2):
                        names.append(f.f_code.co_name)
                        f = f.f_back
                    self._it = names
                return self._it

        def read(o):
            return o.it

        out = []
        o = Looks()
        for i in range(20000):
            if i % 6000 == 5999:
                o = Looks()
                out.append(read(o))
            read(o)
        self.assertEqual(out, [["it", "read"]] * 3)

    def test_the_property_changes(self):
        class Base:
            def __init__(self):
                self._v = None

            @property
            def v(self):
                if self._v is None:
                    self._v = list(range(2))
                return self._v

        class Other(Base):
            v = property(lambda self: "other")

        kept = Base(), Other()
        out = []
        for i in range(24000):
            o = kept[i % 3000 == 2999]
            x = o.v
            if x != [0, 1]:
                out.append(x)
            if i == 18000:
                Base.v = property(lambda self: [0, 1, 2])
            if i == 18010:
                break
        self.assertEqual(out, ["other"] * 6 + [[0, 1, 2]] * 10)


class Assertions(unittest.TestCase):
    def test_that_hold(self):
        n = 0
        for i in range(20000):
            n += len(check_text("ab")) + check_some(1) + check_pair(2, 2)
        self.assertEqual(n, 20000 * 5)

    def test_that_fail(self):
        failed = []
        for i in range(20000):
            bad = i % 5000 == 4999
            try:
                check_text(3 if bad else "x")
            except AssertionError as e:
                failed.append(e.args)
                self.assertEqual(e.__traceback__.tb_next.tb_lineno,
                                 check_text.__code__.co_firstlineno + 1)
            try:
                check_some(None if bad else 0)
            except AssertionError as e:
                failed.append(e.args)
            try:
                check_pair(7 if bad else 1, 7 if bad else 1)
            except AssertionError as e:
                failed.append(e.args)
            try:
                check_pair(1, 2 if bad else 1)
            except AssertionError as e:
                failed.append(e.args)
        self.assertEqual(
            failed, [(), ("nothing there",), ("seven 7",), ()] * 4
        )


if __name__ == "__main__":
    unittest.main()
