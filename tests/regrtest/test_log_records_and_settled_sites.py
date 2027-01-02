"""LogRecord and Formatter in their plain and unusual shapes, static
attribute lookups, and attribute sites that settle on one class."""

import collections
import inspect
import io
import logging
import sys
import threading
import time
import unittest


FIELDS = [
    "name", "msg", "args", "levelname", "levelno", "pathname", "filename",
    "module", "exc_info", "exc_text", "stack_info", "lineno", "funcName",
    "created", "msecs", "relativeCreated", "thread", "threadName",
    "processName", "process", "taskName",
]


def rec(msg="hello", args=(), level=logging.INFO, path="/a/b/mod.py",
        exc=None, func="f", sinfo=None, cls=logging.LogRecord):
    return cls("app", level, path, 12, msg, args, exc, func, sinfo)


class RecordTests(unittest.TestCase):
    def test_fields_in_order(self):
        before = time.time()
        r = rec()
        self.assertEqual(list(r.__dict__), FIELDS)
        self.assertEqual(r.levelname, "INFO")
        self.assertEqual(r.thread, threading.get_ident())
        self.assertEqual(r.threadName, threading.current_thread().name)
        self.assertEqual(r.processName, "MainProcess")
        self.assertIsNone(r.taskName)
        self.assertIsInstance(r.process, int)
        self.assertLess(abs(r.created - before), 60)
        self.assertEqual(r.msecs, int(r.msecs))
        self.assertIs(type(r.msecs), float)
        self.assertGreaterEqual(r.relativeCreated, 0)
        self.assertEqual(repr(r), '<LogRecord: app, 20, /a/b/mod.py, 12, "hello">')

    def test_paths(self):
        for path, want in [
            ("/a/b/mod.py", ("mod.py", "mod")),
            ("mod", ("mod", "mod")),
            ("", ("", "")),
            ("/a/b/", ("", "")),
            (".hidden", (".hidden", ".hidden")),
            ("/x/..a.b", ("..a.b", "..a")),
            ("/x/...a", ("...a", "...a")),
            ("a.b/c", ("c", "c")),
            ("a.tar.gz", ("a.tar.gz", "a.tar")),
            ("dot.", ("dot.", "dot")),
        ]:
            for _ in range(2):
                r = rec(path=path)
                self.assertEqual((r.filename, r.module), want, path)
        r = rec(path=None)
        self.assertEqual((r.filename, r.module), (None, "Unknown module"))

    def test_args(self):
        d = {"a": 1}
        self.assertIs(rec(args=(d,)).args, d)
        self.assertEqual(rec(args=({},)).args, ({},))
        self.assertEqual(rec(args=(0,)).args, (0,))
        self.assertEqual(rec(args=(d, 1)).args, (d, 1))
        self.assertIsNone(rec(args=None).args)
        od = collections.OrderedDict(a=2)
        self.assertIs(rec(args=(od,)).args, od)
        cm = collections.ChainMap({"a": 3})
        self.assertIs(rec(args=(cm,)).args, cm)
        self.assertEqual(rec("%(a)s", (cm,)).getMessage(), "3")
        obj = object()
        self.assertEqual(rec(args=(obj,)).args, (obj,))

    def test_levels(self):
        self.assertEqual(rec(level=33).levelname, "Level 33")
        logging.addLevelName(33, "ODD")
        try:
            self.assertEqual(rec(level=33).levelname, "ODD")
        finally:
            del logging._levelToName[33], logging._nameToLevel["ODD"]
        self.assertEqual(rec(level=33).levelname, "Level 33")
        self.assertEqual(rec(level=True).levelno, True)

    def test_switches(self):
        for flag, names in [
            ("logThreads", ["thread", "threadName"]),
            ("logProcesses", ["process"]),
            ("logMultiprocessing", ["processName"]),
            ("logAsyncioTasks", ["taskName"]),
        ]:
            setattr(logging, flag, False)
            try:
                r = rec()
            finally:
                setattr(logging, flag, True)
            for n in names:
                self.assertIsNone(getattr(r, n))
            self.assertEqual(list(r.__dict__), FIELDS)

    def test_subclasses(self):
        class Plain(logging.LogRecord):
            pass

        class Prop(logging.LogRecord):
            seen = ()

            @property
            def msg(self):
                return self._m

            @msg.setter
            def msg(self, v):
                self._m = [v]

        class Hook(logging.LogRecord):
            def __setattr__(self, name, value):
                super().__setattr__(name, value)
                if name != "names":
                    self.__dict__.setdefault("names", []).append(name)

        self.assertEqual(list(rec(cls=Plain).__dict__), FIELDS)
        self.assertEqual(rec(cls=Prop).msg, ["hello"])
        self.assertEqual(rec(cls=Hook).names, FIELDS)

    def test_replaced_helpers(self):
        real = time.time_ns
        time.time_ns = lambda: 1_677_903_920_999_999_900
        try:
            r = rec()
        finally:
            time.time_ns = real
        self.assertEqual((r.created, r.msecs), (1677903921.0, 0.0))
        real = logging.getLevelName
        logging.getLevelName = lambda n: "L%d" % n
        try:
            r = rec()
        finally:
            logging.getLevelName = real
        self.assertEqual(r.levelname, "L20")

    def test_thread_names(self):
        out = []

        def go():
            out.append(rec().threadName)
            threading.current_thread().name = "renamed"
            out.append(rec().threadName)

        t = threading.Thread(target=go, name="worker")
        t.start()
        t.join()
        self.assertEqual(out, ["worker", "renamed"])

    def test_task_names(self):
        import asyncio
        out = []

        async def one():
            out.append(rec().taskName)
            asyncio.current_task().set_name("other")
            out.append(rec().taskName)

        async def main():
            await asyncio.create_task(one(), name="first")
            asyncio.get_running_loop().call_soon(
                lambda: out.append(rec().taskName))
            await asyncio.sleep(0)

        asyncio.run(main())
        self.assertEqual(out, ["first", "other", None])
        self.assertIsNone(rec().taskName)

    def test_traced(self):
        names = set()

        def trace(frame, event, arg):
            names.add(frame.f_code.co_name)

        old = sys.gettrace()
        sys.settrace(trace)
        try:
            r = rec("%s", ("x",))
            text = logging.Formatter("%(levelname)s %(message)s").format(r)
        finally:
            sys.settrace(old)
        self.assertEqual(text, "INFO x")
        self.assertLessEqual(
            {"__init__", "getLevelName", "basename", "getMessage",
             "formatMessage", "usesTime"}, names)


class FormatTests(unittest.TestCase):
    def test_messages(self):
        f = logging.Formatter("%(levelname)-8s|%(name)s|%(lineno)04d|%(message)s")
        for msg, args, want in [
            ("plain", (), "plain"),
            ("100%", (), "100%"),
            ("%d of %s", (3, "x"), "3 of x"),
            ("%5.2f", (3.14159,), " 3.14"),
            ("%r", ([1, "a"],), "[1, 'a']"),
            ("%(a)s", ({"a": 1},), "1"),
            (17, (), "17"),
            (["x"], None, "['x']"),
            ("caf\xe9 %s", ("\u20ac",), "caf\xe9 \u20ac"),
        ]:
            r = rec(msg, args)
            self.assertEqual(f.format(r), "INFO    |app|0012|" + want)
            self.assertEqual(r.message, want)
            self.assertNotIn("asctime", r.__dict__)

    def test_wrong_arguments(self):
        f = logging.Formatter("%(message)s")
        r = rec("%d %d", (1,))
        with self.assertRaises(TypeError):
            f.format(r)
        self.assertNotIn("message", r.__dict__)
        with self.assertRaisesRegex(ValueError, "nope"):
            logging.Formatter("%(nope)s").format(rec())

    def test_times(self):
        class Base(logging.Formatter):
            converter = time.gmtime

        r = rec()
        r.created, r.msecs = 993763200.25, 250.0
        fmt = "%(asctime)s %(message)s"
        self.assertEqual(Base(fmt).format(r), "2001-06-28 21:20:00,250 hello")
        self.assertEqual(r.asctime, "2001-06-28 21:20:00,250")
        f = logging.Formatter(fmt)
        f.converter = time.gmtime
        self.assertEqual(f.format(r), "2001-06-28 21:20:00,250 hello")
        f.converter = lambda secs: time.gmtime(0)
        self.assertEqual(f.format(r), "1970-01-01 00:00:00,250 hello")
        f = logging.Formatter(fmt)
        self.assertEqual(
            f.format(r),
            time.strftime("%Y-%m-%d %H:%M:%S", time.localtime(r.created))
            + ",250 hello")
        self.assertEqual(
            Base(fmt, "%H.%M").format(r), "21.20 hello")
        f = Base(fmt)
        f.default_msec_format = "%s.%03d"
        self.assertEqual(f.format(r), "2001-06-28 21:20:00.250 hello")
        f.default_msec_format = None
        self.assertEqual(f.format(r), "2001-06-28 21:20:00 hello")

        class Other(Base):
            default_time_format = "%d/%m"

        self.assertEqual(Other(fmt).format(r), "28/06,250 hello")
        if sys.platform != "win32":
            r.created = -1.5
            self.assertEqual(Base(fmt).format(r)[:19], "1969-12-31 23:59:58")

    def test_overridden_steps(self):
        class Msg(logging.LogRecord):
            def getMessage(self):
                return "mine"

        class Time(logging.Formatter):
            def formatTime(self, record, datefmt=None):
                return "now"

        class Text(logging.Formatter):
            def formatMessage(self, record):
                return super().formatMessage(record).upper()

        f = logging.Formatter("%(message)s")
        self.assertEqual(f.format(rec(cls=Msg)), "mine")
        self.assertEqual(Time("%(asctime)s").format(rec()), "now")
        self.assertEqual(Text("%(message)s").format(rec()), "HELLO")
        f.usesTime = lambda: True
        r = rec()
        f.format(r)
        self.assertIn("asctime", r.__dict__)
        f = logging.Formatter("%(message)s")
        f._style.format = lambda record: "style"
        self.assertEqual(f.format(rec()), "style")

    def test_styles_defaults_and_errors(self):
        self.assertEqual(
            logging.Formatter("{levelname}:{message}", style="{").format(rec()),
            "INFO:hello")
        self.assertEqual(
            logging.Formatter("%(who)s %(message)s",
                              defaults={"who": "me"}).format(rec()),
            "me hello")
        try:
            1 / 0
        except ZeroDivisionError:
            r = rec(exc=sys.exc_info())
        text = logging.Formatter("%(message)s").format(r)
        self.assertTrue(text.startswith("hello\nTraceback"), text)
        self.assertTrue(text.endswith("ZeroDivisionError: division by zero"))
        self.assertEqual(
            logging.Formatter("%(message)s").format(rec(sinfo="Stack")),
            "hello\nStack")

    def test_whole_logger(self):
        out = io.StringIO()
        log = logging.Logger("whole", logging.DEBUG)
        h = logging.StreamHandler(out)
        h.setFormatter(logging.Formatter(
            "%(name)s %(levelname)s %(funcName)s %(message)s"))
        log.addHandler(h)
        for i in range(300):
            log.info("n %d", i)
            if i % 100 == 0:
                log.warning("w", extra={"k": i})
        lines = out.getvalue().splitlines()
        self.assertEqual(len(lines), 303)
        self.assertEqual(lines[0], "whole INFO test_whole_logger n 0")
        self.assertEqual(lines[1], "whole WARNING test_whole_logger w")
        self.assertEqual(lines[-1], "whole INFO test_whole_logger n 299")
        with self.assertRaises(KeyError):
            log.info("x", extra={"message": 1})


class Meta(type):
    meta_only = 1
    both = "meta"


class Slotted:
    __slots__ = ("s",)


class Static(metaclass=Meta):
    both = "class"
    plain = 5

    def __init__(self):
        self.inst = 1
        self.prop = 2

    @property
    def prop(self):
        raise AssertionError("run")

    @prop.setter
    def prop(self, v):
        pass

    def __getattr__(self, name):
        raise AssertionError("run")


class StaticLookupTests(unittest.TestCase):
    def test_lookups(self):
        g = inspect.getattr_static
        x = Static()
        for _ in range(60):
            self.assertEqual(g(x, "inst"), 1)
            self.assertIs(g(x, "prop"), Static.__dict__["prop"])
            self.assertEqual(g(x, "both"), "class")
            self.assertEqual(g(x, "plain"), 5)
            self.assertEqual(g(x, "meta_only", "no"), "no")
            self.assertEqual(g(Static, "meta_only"), 1)
            self.assertEqual(g(Static, "both"), "class")
            with self.assertRaises(AttributeError):
                g(x, "nothing")
        self.assertIs(g(Slotted(), "s"), Slotted.__dict__["s"])
        self.assertEqual(g(3, "nothing", None), None)
        self.assertIs(g([], "append"), list.__dict__["append"])
        x.__dict__["plain"] = 6
        self.assertEqual(g(x, "plain"), 6)
        Static.later = 7
        self.assertEqual(g(x, "later"), 7)
        del Static.later
        self.assertEqual(g(x, "later", None), None)

    def test_traced(self):
        names = []

        def trace(frame, event, arg):
            names.append(frame.f_code.co_name)

        old = sys.gettrace()
        sys.settrace(trace)
        try:
            v = inspect.getattr_static(Static, "plain")
        finally:
            sys.settrace(old)
        self.assertEqual(v, 5)
        self.assertIn("_check_class", names)


def read_all(objs):
    total = 0
    for o in objs:
        total += o.v + o.w
    return total


class SettledSiteTests(unittest.TestCase):
    def test_sites_settle(self):
        def make(k, prop=False):
            class C:
                def __init__(self, v):
                    if k % 2:
                        self.w = 1
                    self.v = v
                    if not k % 2:
                        self.w = 1
            if prop:
                C.v = property(lambda self: self.__dict__["v"] * 10,
                               lambda self, x: self.__dict__.__setitem__("v", x))
            return C

        for _ in range(3):
            many = [make(k)(k) for k in range(12)]
            for _ in range(40):
                self.assertEqual(read_all(many), 66 + 12)
            one = make(0)
            same = [one(k) for k in range(100)]
            for _ in range(20):
                self.assertEqual(read_all(same), 4950 + 100)
            # The class it settled on changes under it.
            one.w = property(lambda self: 5, lambda self, v: None)
            self.assertEqual(read_all(same), 4950 + 500)
            del one.w
            self.assertEqual(read_all(same), 4950 + 100)
            mixed = same + many + [make(0, True)(2)]
            for _ in range(20):
                self.assertEqual(read_all(mixed), 4950 + 100 + 66 + 12 + 21)


if __name__ == "__main__":
    unittest.main()
