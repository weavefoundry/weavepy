#!/usr/bin/env python3.14
"""Write the signatures of the functions that CPython has in C.

`inspect.signature` reads them from `__text_signature__`, which WeavePy's
native functions take from the file this writes, one line for each:

    python3.14 tools/gen_text_signatures.py > \
        crates/weavepy-vm/src/text_signatures.txt

Run it with the CPython release that WeavePy follows. A line is a function's
module and qualified name, then its signature; one of `*.__name__` stands for
the methods of that name that have no line of their own. The functions in
`NATIVE` are in Python in CPython, and native in WeavePy.
"""

import ast
import collections
import importlib
import inspect
import sys
import types
import warnings

MODULES = """
_abc _asyncio _bisect _codecs _collections _contextvars _csv _ctypes _datetime
_decimal _elementtree _functools _heapq _imp _io _json _locale _lsprof _lzma
_bz2 _md5 _multiprocessing _opcode _operator _pickle _posixsubprocess _queue
_random _sha1 _sha2 _sha3 _blake2 _hashlib _hmac _signal _socket _sqlite3
_sre _ssl _stat _statistics _string _struct _symtable _thread _tokenize
_tracemalloc _typing _uuid _warnings _weakref _zoneinfo _zstd array atexit
binascii builtins cmath errno faulthandler fcntl gc grp itertools marshal
math mmap posix pwd pyexpat resource select signal sys syslog termios time
types unicodedata zlib
""".split()

NATIVE = """
asyncio.events:BaseDefaultEventLoopPolicy asyncio.tasks:Task
asyncio.base_events:BaseEventLoop asyncio.events:Handle
asyncio.events:TimerHandle collections:Counter collections:OrderedDict
copy enum fnmatch fractions:Fraction functools hashlib heapq
json.encoder json.decoder keyword logging:Logger os posixpath queue
random:Random random:SystemRandom re shutil statistics tempfile threading
typing types:DynamicClassAttribute weakref xml.etree.ElementTree
xml.etree.ElementTree:Element base64 bisect contextlib datetime:date
datetime:datetime datetime:time datetime:timedelta datetime:timezone io
operator secrets string textwrap timeit traceback uuid:UUID
""".split()


def special(name):
    return name.startswith("__") and name.endswith("__")


def text_of(function):
    """The signature of a function in Python, or None if its defaults can't
    be written down."""
    try:
        signature = inspect.signature(function)
    except (TypeError, ValueError):
        return None
    signature = signature.replace(
        parameters=[
            p.replace(annotation=p.empty) for p in signature.parameters.values()
        ],
        return_annotation=signature.empty,
    )
    text = str(signature)
    try:
        ast.parse(f"def f{text}: pass")
    except SyntaxError:
        return None
    for p in signature.parameters.values():
        if p.default is not p.empty and type(p.default) not in (
            int, float, str, bytes, bool, type(None),
        ):
            return None
    return text


def main():
    warnings.simplefilter("ignore")
    lines = {}

    def add(module, name, text):
        if text and module not in (None, "__main__"):
            # (Some are written over several lines.)
            lines.setdefault(f"{module}.{name}", " ".join(text.split()))

    def members(cls, python):
        for name, value in vars(cls).items():
            key = f"{cls.__qualname__}.{name}"
            if isinstance(value, (staticmethod, classmethod)):
                value = value.__func__
            if isinstance(value, types.FunctionType):
                if python and not special(name):
                    text = text_of(value)
                    if text and text.startswith("(self"):
                        text = "($" + text[1:]
                    add(cls.__module__, key, text)
            elif not isinstance(value, type):
                add(cls.__module__, key, getattr(value, "__text_signature__", None))

    def everything(module, python, only=None):
        for name, value in sorted(vars(module).items()):
            if only is not None and name != only:
                continue
            if isinstance(value, type):
                members(value, python)
            elif isinstance(value, types.FunctionType):
                if python and value.__module__ == module.__name__:
                    add(module.__name__, name, text_of(value))
            elif isinstance(value, types.BuiltinFunctionType):
                text = getattr(value, "__text_signature__", None)
                if text and text.startswith("($self"):
                    text = "($module" + text[len("($self"):]
                add(getattr(value, "__module__", None) or module.__name__, name, text)

    for name in MODULES:
        try:
            module = importlib.import_module(name)
        except ImportError:
            print(f"no module {name}", file=sys.stderr)
            continue
        everything(module, False)
    for name in NATIVE:
        name, _, only = name.partition(":")
        everything(importlib.import_module(name), True, only or None)
    # What most of the special methods of a name have is said once.
    common = collections.defaultdict(collections.Counter)
    for key, text in lines.items():
        name = key.rpartition(".")[2]
        if special(name) and text.startswith(("($self", "($type")):
            common[name][text] += 1
    for name, texts in common.items():
        [(text, _)] = texts.most_common(1)
        for key in [k for k, t in lines.items() if t == text]:
            if key.rpartition(".")[2] == name:
                del lines[key]
        lines[f"*.{name}"] = text
    for key in sorted(lines):
        sys.stdout.write(key + lines[key] + "\n")


main()
