"""What popular packages ask of the language: a class's own __dict__ and
__weakref__ descriptors (pluggy, inspect.getattr_static), "%" with any
mapping (docutils), html as a package (Markdown), and a list subclass that
calls list.append(self, x)."""

import collections
import importlib.util
import inspect
import types
import weakref


def raises(kind, f, *args):
    try:
        f(*args)
    except kind as e:
        return str(e)
    raise AssertionError("no " + kind.__name__)


class Plain:
    pass


class Sub(Plain):
    pass


class Other:
    pass


class Slotted:
    __slots__ = ("x", "__dict__")


def check_dict_descriptor():
    for cls in (Plain, Slotted):
        d = cls.__dict__["__dict__"]
        assert type(d) is types.GetSetDescriptorType
        assert not isinstance(d, types.MemberDescriptorType)
        assert repr(d) == "<attribute '__dict__' of '%s' objects>" % cls.__name__
        assert d.__name__ == "__dict__" and d.__objclass__ is cls
        assert inspect.isgetsetdescriptor(d) and inspect.isdatadescriptor(d)
        assert not inspect.ismemberdescriptor(d)
        o = cls()
        o.a = 1
        assert d.__get__(o, cls) == {"a": 1}
        assert d.__get__(o) is o.__dict__
        assert d.__get__(None, cls) is d
        raises(TypeError, d.__get__, None)
        raises(TypeError, d.__get__, 5)
        raises(TypeError, d.__get__, Other())
        new = {"q": 1}
        d.__set__(o, new)
        assert o.q == 1 and not hasattr(o, "a")
        raises(TypeError, d.__set__, o, 3)
        raises(TypeError, d.__set__, Other(), {})
        d.__delete__(o)
        assert o.__dict__ == {}
        raises(TypeError, d, o)
    s = Sub()
    s.b = 2
    assert Plain.__dict__["__dict__"].__get__(s, Sub) == {"b": 2}
    assert "__dict__" not in Sub.__dict__
    assert type(Slotted.__dict__["x"]) is types.MemberDescriptorType
    assert repr(Slotted.__dict__["x"]) == "<member 'x' of 'Slotted' objects>"


def check_weakref_descriptor():
    d = Plain.__dict__["__weakref__"]
    assert type(d) is types.GetSetDescriptorType
    assert repr(d) == "<attribute '__weakref__' of 'Plain' objects>"
    o = Plain()
    assert d.__get__(o, Plain) is None
    r = weakref.ref(o)
    assert d.__get__(o) is r is o.__weakref__
    assert "not writable" in raises(AttributeError, d.__set__, o, 1)
    assert "not writable" in raises(AttributeError, d.__delete__, o)


def check_getattr_static():
    class Hooks:
        def hook(self):
            pass

    h = Hooks()
    h.own = 5
    assert inspect.getattr_static(h, "own") == 5
    assert inspect.getattr_static(h, "hook") is Hooks.__dict__["hook"]
    assert inspect.getattr_static(h, "gone", None) is None
    assert inspect.getattr_static(Hooks, "hook") is Hooks.__dict__["hook"]
    found = inspect.getattr_static(Plain(), "__dict__")
    assert found is Plain.__dict__["__dict__"]


class Missing(dict):
    def __missing__(self, key):
        return "<" + key + ">"


class Asked(dict):
    def __getitem__(self, key):
        return "got " + key


class Text(str):
    pass


class Shown(str):
    def __str__(self):
        return "shown"


class Inliner:
    start = "(^|x)"
    end = "$"
    pattern = "%(start)s.%(end)s"


def check_percent():
    assert Inliner.pattern % vars(Inliner) == "(^|x).$"
    pair = "%(a)s_%(b)s"
    for t in (pair, Text(pair)):
        for _ in range(3):
            assert t % types.MappingProxyType({"a": 1, "b": "x"}) == "1_x"
            assert t % collections.ChainMap({"a": 1}, {"b": 2}) == "1_2"
            assert t % collections.UserDict(a=1, b=2) == "1_2"
            assert t % collections.OrderedDict(a=1, b=2) == "1_2"
            assert t % collections.defaultdict(int, a=5) == "5_0"
            assert t % Missing(a=1) == "1_<b>"
            assert t % Asked(a=1) == "got a_got b"
            assert t % Missing(a=Text("x"), b=Shown("y")) == "x_shown"
            assert type(t % Missing(a=1, b=2)) is str
        assert raises(KeyError, t.__mod__, {"a": 1}) == "'b'"
    proxy = types.MappingProxyType({"a": 1})
    assert "plain" % proxy == "plain"
    assert "%s" % proxy == str(proxy)
    assert "plain" % [1, 2] == "plain" and "plain" % range(3) == "plain"
    for value in ({1}, 5, "x", types.SimpleNamespace(a=1)):
        assert raises(TypeError, "%(a)s".__mod__, value) == (
            "format requires a mapping")
        assert raises(TypeError, "plain".__mod__, value) == (
            "not all arguments converted during string formatting")
    assert "list indices" in raises(TypeError, "%(a)s".__mod__, [1, 2])


def check_percent_leaves_an_argument():
    # What indexes by a key may go unused; a tuple, a string, a deque, and,
    # with a bytes template, a bytes or a bytearray may not.
    class Data(bytes):
        pass

    text, data = "string", "bytes"
    unused = "not all arguments converted during %s formatting"
    maps = ({"a": 1}, Missing(a=1), [1], range(2), memoryview(b"1"))
    octets = (b"1", bytearray(b"1"), Data(b"1"))
    rest = ("1", Text("1"), (1,), 1, None, {1}, collections.deque([1]))
    for value in maps + octets:
        assert "no format" % value == "no format"
    for value in maps:
        assert b"no format" % value == b"no format"
        assert bytearray(b"no format") % value == b"no format"
    for value in rest:
        assert raises(TypeError, lambda: "no format" % value) == unused % text
    for value in rest + octets:
        for template in (b"no format", bytearray(b"no format"), Data(b"no")):
            found = raises(TypeError, lambda: template % value)
            assert found == unused % data, (template, value, found)
    message = raises(TypeError, lambda: b"%s" % Missing(a=1))
    assert message.endswith("implements __bytes__, not 'Missing'"), message


def check_html_package():
    import html
    import html.entities
    import html.parser

    assert list(html.__path__) is not None
    assert html.__package__ == html.parser.__package__ == "html"
    assert html.__spec__.submodule_search_locations is not None
    # Markdown runs a second copy of the module, to change it.
    spec = importlib.util.find_spec("html.parser")
    assert spec.name == "html.parser" and spec.parent == "html"
    copy = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(copy)
    assert copy.HTMLParser is not html.parser.HTMLParser
    seen = []

    class Tags(copy.HTMLParser):
        def handle_starttag(self, tag, attrs):
            seen.append((tag, attrs))

    Tags().feed("<a href='x&amp;y'>t</a>")
    assert seen == [("a", [("href", "x&y")])]


class Stack(list):
    def push(self, item):
        list.append(self, item)
        return len(self)


def check_unbound_method():
    for _ in range(3):
        s = Stack()
        for i in range(200):
            assert s.push(i) == i + 1
        assert s == list(range(200))
    for bad in ({}, (), 5):
        for _ in range(20):
            assert "append" in raises(TypeError, list.append, bad, 1)
    raises(TypeError, list.append)
    for _ in range(20):
        raises(TypeError, list.append, Stack())
        raises(TypeError, list.append, Stack(), 1, 2)
        raises(TypeError, dict.get, [], 1)


def main():
    for _ in range(40):
        check_dict_descriptor()
        check_weakref_descriptor()
        check_getattr_static()
        check_percent()
        check_percent_leaves_an_argument()
        check_unbound_method()
    check_html_package()


main()
print("ok")
