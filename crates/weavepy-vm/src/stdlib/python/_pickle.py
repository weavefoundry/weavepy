"""WeavePy's `_pickle` accelerator and compatibility implementation.

CPython's `_pickle` is a C rewrite of `pickle.py`; `pickle.py` imports it
for the fast paths and `test_pickle` runs its matrix against both lanes.
WeavePy uses guarded native encoding and decoding for supported protocol
4/5 built-in data. Other operations use the pure-Python implementation
under the accelerator's names, with the C module's error discipline.
Where the pure engine
leaks `IndexError` / `struct.error` on malformed input and tolerates
sloppy `__reduce__` values, the C one raises `UnpicklingError` /
`PicklingError`, and `test_pickle`'s C lanes assert exactly that
(`CUnpicklerTests.bad_stack_errors == (UnpicklingError,)`). The
subclasses below reproduce that discipline; identity probes
(`pickle.Pickler is pickle._Pickler`) keep distinguishing the lanes just
as on CPython.

Import order is self-untangling. `import pickle` first: pickle's early
`from _pickle import PickleBuffer` starts this module, whose
`from pickle import …` below can't resolve yet (PickleError isn't
defined at that point), so it raises ImportError, pickle falls back to
its pure definitions, and pickle's *final* `from _pickle import …`
re-imports this module successfully. `import _pickle` first: the
`from pickle import …` below fully initializes pickle (its own
`from _pickle import …` attempts see this half-built module and fall
back), then resolves. When this module finishes, it updates pickle's
public entry points. Either way both modules share one set of classes.
"""

import io as _io
import sys as _sys
from struct import unpack as _unpack

from pickle import (
    PickleError,
    PicklingError,
    UnpicklingError,
    PickleBuffer,
    HIGHEST_PROTOCOL,
    DEFAULT_PROTOCOL,
    MARK as _MARK,
    FRAME as _FRAME,
    UNICODE as _UNICODE,
    LIST as _LIST,
    PERSID as _PERSID,
    _Pickler,
    _Unpickler,
    _Framer,
    _Unframer,
    _Stop,
)

__all__ = [
    "PickleError",
    "PicklingError",
    "UnpicklingError",
    "PickleBuffer",
    "Pickler",
    "Unpickler",
    "dump",
    "dumps",
    "load",
    "loads",
]


_PICKLER_INIT = _Pickler.__init__
_PICKLER_INIT_CODE = _PICKLER_INIT.__code__
_UNPICKLER_INIT = _Unpickler.__init__
_UNPICKLER_INIT_CODE = _UNPICKLER_INIT.__code__
_native_dumps = None
_native_loads = None
# `try_dump(pickler, obj)` and `try_load(unpickler)`: the native engine
# behind the pickler and unpickler objects (see the end of the module).
_native_dump = None
_native_load = None
_FRAME_TARGET = 64 * 1024


class _PendingMemo(dict):
    """A pickler's memo after a dump the native engine encoded: the
    objects that dump memoized, in memo order, entered as
    `{id(obj): (index, obj)}` at the memo's first use. `None` stands for
    a temporary the dump memoized (an instance's default state), which
    nothing can refer to again; it takes a placeholder of its own."""

    # (`_more` is the native engine's, for the pickler's next dumps, which
    # add what they memoize to `_objs`; it is of no use once that is gone.)
    __slots__ = ("_objs", "_more")

    def __init__(self, objs):
        self._objs = objs
        self._more = None

    def _fill(self):
        objs = self._objs
        if objs is not None:
            self._objs = self._more = None
            put = dict.__setitem__
            for index, obj in enumerate(objs):
                if obj is None:
                    obj = []
                put(self, id(obj), (index, obj))
        return self

    def _plain(self):
        return dict.copy(self._fill())

    def clear(self):
        self._objs = self._more = None
        dict.clear(self)


def _filled(name):
    method = getattr(dict, name)

    def call(self, *args, **kwargs):
        return method(self._fill(), *args, **kwargs)

    call.__name__ = name
    call.__qualname__ = "_PendingMemo." + name
    return call


for _name in ("__len__", "__iter__", "__contains__", "__getitem__",
              "__setitem__", "__delitem__", "__eq__", "__ne__", "__repr__",
              "__reversed__", "__or__", "__ror__", "__ior__", "get", "keys",
              "values", "items", "copy", "pop", "popitem", "setdefault",
              "update"):
    setattr(_PendingMemo, _name, _filled(_name))
del _name, _filled


def _write_encoded(write, data):
    """Write a natively encoded pickle as the C pickler writes one to its
    file: a small one whole; a larger one frame by frame, with a large
    bytes-like object's header and payload (which the stream holds
    outside the frames) on their own."""
    n = len(data)
    if n <= _FRAME_TARGET or data[1] < 4:   # (no frames below protocol 4)
        write(data)
        return
    start = 0
    pos = 2
    while pos < n:
        op = data[pos]
        if op == 0x95:                                  # FRAME
            end = pos + 9 + int.from_bytes(data[pos + 1:pos + 9], "little")
            write(data[start:end])
            start = pos = end
            continue
        if op == 0x8e or op == 0x8d or op == 0x96:      # BINBYTES8, ...
            head = pos + 9
        elif op == 0x42 or op == 0x58:                  # BINBYTES, BINUNICODE
            head = pos + 5
        else:
            break
        end = head + int.from_bytes(data[pos + 1:head], "little")
        write(data[start:head])
        write(memoryview(data)[head:end])
        start = pos = end
    if start < n:
        write(data[start:])


class Pickler(_Pickler):
    """The accelerator Pickler: the pure engine plus the C module's
    `save_reduce` argument validation (`Modules/_pickle.c:save_reduce`):
    `__newobj_ex__` args must be `(cls, tuple, dict)`, the
    listitems/dictitems elements must be *iterators* (the pure engine
    tolerates any iterable), and a state setter must be callable. Like
    the C object, a Pickler mid-`dump` rejects reentrant `dump` /
    `__init__` calls with RuntimeError instead of corrupting its state
    (test_concurrent_pickler_dump*)."""

    _weavepy_active = False

    # The C accelerator's Argument Clinic signature — all four are
    # positional-or-keyword there (the pure engine makes fix_imports/
    # buffer_callback keyword-only); inspect.signature(_pickle.Pickler)
    # must render it exactly (test_inspect test_signature_on_builtin_class).
    def __init__(self, file, protocol=None, fix_imports=True,
                 buffer_callback=None):
        if self._weavepy_active:
            raise RuntimeError(
                "Pickler.__init__() called while a dump is in progress")
        init = _Pickler.__init__
        if init is not _PICKLER_INIT or init.__code__ is not _PICKLER_INIT_CODE:
            # (A replaced base initializer runs.)
            init(self, file, protocol, fix_imports=fix_imports,
                 buffer_callback=buffer_callback)
            return
        # `_Pickler.__init__`, its framer left to the first dump the pure
        # engine runs (`_dump_pure`): the native engine needs none.
        if protocol is None:
            protocol = DEFAULT_PROTOCOL
        if protocol < 0:
            protocol = HIGHEST_PROTOCOL
        elif not 0 <= protocol <= HIGHEST_PROTOCOL:
            raise ValueError("pickle protocol must be <= %d" % HIGHEST_PROTOCOL)
        if buffer_callback is not None and protocol < 5:
            raise ValueError("buffer_callback needs protocol >= 5")
        self._buffer_callback = buffer_callback
        try:
            self._file_write = file.write
        except AttributeError:
            raise TypeError("file must have a 'write' attribute")
        self.framer = None
        self.memo = {}
        self.proto = int(protocol)
        self.bin = protocol >= 1
        self.fast = 0
        self.fix_imports = fix_imports and protocol < 3

    def dump(self, obj):
        if self._weavepy_active:
            raise RuntimeError("Pickler already in use by another dump")
        if _native_dump is not None:
            # A pickler as its constructor left it, of a class that adds
            # nothing the native engine reads: the engine's bytes, and
            # the memo the dump leaves for the next one (`_PendingMemo`).
            # (Its reductions, and the file's `write`, may run code that
            # comes back here.)
            self._weavepy_active = True
            try:
                result = _native_dump(self, obj)
                if result is not None:
                    data = result[0]
                    if len(data) <= _FRAME_TARGET:
                        self._file_write(data)
                    else:
                        _write_encoded(self._file_write, data)
            finally:
                self._weavepy_active = False
            if result is not None:
                objs = result[1]
                if objs:
                    self.memo = _PendingMemo(objs)
                return
        return self._dump_pure(obj)

    def _dump_pure(self, obj):
        # `dump` by the pure engine, which works on a plain dict memo and
        # writes through a framer.
        if hasattr(self, "_file_write"):
            memo = self.memo
            if type(memo) is _PendingMemo:
                self.memo = memo._plain()
            if self.framer is None:
                framer = self.framer = _Framer(self._file_write)
                self.write = framer.write
                self._write_large_bytes = framer.write_large_bytes
        self._weavepy_active = True
        try:
            return _Pickler.dump(self, obj)
        finally:
            self._weavepy_active = False

    def clear_memo(self):
        # (In place, for whoever holds the memo; a plain dict from here.)
        memo = self.memo
        memo.clear()
        if type(memo) is not dict:
            self.memo = {}

    def save_reduce(self, func, args, state=None, listitems=None,
                    dictitems=None, state_setter=None, *, obj=None):
        # Message wording follows 3.14's `Modules/_pickle.c:save_reduce`
        # (pickletester test_bad_newobj_ex_args, test_bad_object_list_items,
        # test_bad_object_dict_items, test_bad_state_setter).
        if getattr(func, "__name__", "") == "__newobj_ex__" and \
                isinstance(args, tuple) and len(args) == 3:
            _, newargs, kwargs = args
            if not isinstance(newargs, tuple):
                raise PicklingError(
                    "second argument to __newobj_ex__() must be a tuple, "
                    "not %s" % type(newargs).__name__)
            if not isinstance(kwargs, dict):
                raise PicklingError(
                    "third argument to __newobj_ex__() must be a dict, "
                    "not %s" % type(kwargs).__name__)
        if listitems is not None and not hasattr(type(listitems), "__next__"):
            raise PicklingError(
                "fourth item of the tuple returned by __reduce__ "
                "must be an iterator, not %s" % type(listitems).__name__)
        if dictitems is not None:
            if not hasattr(type(dictitems), "__next__"):
                raise PicklingError(
                    "fifth item of the tuple returned by __reduce__ "
                    "must be an iterator, not %s" % type(dictitems).__name__)
            dictitems = self._checked_dict_items(dictitems)
        if state_setter is not None and not callable(state_setter):
            raise PicklingError(
                "sixth item of the tuple returned by __reduce__ "
                "must be callable, not %s" % type(state_setter).__name__)
        return _Pickler.save_reduce(self, func, args, state, listitems,
                                    dictitems, state_setter, obj=obj)

    @staticmethod
    def _checked_dict_items(items):
        # `_pickle.c:batch_dict` rejects a non-2-tuple item with TypeError
        # where the pure engine's `for k, v in items` raises ValueError.
        for item in items:
            if not isinstance(item, tuple) or len(item) != 2:
                raise TypeError("dict items iterator must return 2-tuples")
            yield item


class _BoundBuiltinMethod:
    """A bound `_MethodDescriptor`: the shim analogue of a bound C
    method. The `__class__` lie makes `inspect.isbuiltin` hold, which
    is what pydoc's `_is_bound_method` checks before rendering
    "method of _pickle.Pickler instance" (test_pydoc
    test_bound_builtin_method)."""

    __slots__ = ("_descr", "__self__")

    def __init__(self, descr, obj):
        self._descr = descr
        self.__self__ = obj

    @property
    def __class__(self):
        import types
        return types.BuiltinFunctionType

    @property
    def __name__(self):
        return self._descr.__name__

    @property
    def __qualname__(self):
        return self._descr.__qualname__

    @property
    def __doc__(self):
        return self._descr.__doc__

    @property
    def __text_signature__(self):
        return self._descr.__text_signature__

    @property
    def __func__(self):
        return self._descr

    def __call__(self, *args, **kwargs):
        return self._descr._func(self.__self__, *args, **kwargs)

    def __repr__(self):
        return "<built-in method %s of %s object at %#x>" % (
            self.__name__, type(self.__self__).__name__, id(self.__self__))


# The C accelerator's `method_descriptor` face for a shim method:
# `inspect.ismethoddescriptor` is true (a `__get__` with no `__set__`
# on the type), and `__objclass__`/`__text_signature__` feed pydoc's
# "dump(self, obj, /) unbound _pickle.Pickler method" summary
# (test_pydoc test_unbound_builtin_method). No class docstring —
# `__doc__` must stay a slot carrying the wrapped function's doc.
class _MethodDescriptor:
    __slots__ = ("_func", "__objclass__", "__text_signature__",
                 "__name__", "__qualname__", "__doc__")

    def __init__(self, func, objclass, text_signature):
        self._func = func
        self.__objclass__ = objclass
        self.__text_signature__ = text_signature
        self.__name__ = func.__name__
        self.__qualname__ = "%s.%s" % (objclass.__name__, func.__name__)
        self.__doc__ = func.__doc__

    @property
    def __module__(self):
        return "_pickle"

    def __get__(self, obj, objtype=None):
        if obj is None:
            return self
        return _BoundBuiltinMethod(self, obj)

    def __call__(self, *args, **kwargs):
        return self._func(*args, **kwargs)

    def __repr__(self):
        return "<method '%s' of '_pickle.%s' objects>" % (
            self.__name__, self.__objclass__.__name__)


# `Pickler.dump` is a `method_descriptor` in the C module; rebind the
# plain function through the shim descriptor so introspection matches.
Pickler.dump = _MethodDescriptor(
    Pickler.__dict__["dump"], Pickler, "($self, obj, /)")
_DUMP = Pickler.__dict__["dump"]
_DUMP_FUNC = _DUMP._func


def _dump_declined(pickler, obj):
    # `dump` once the native engine has turned the call down: the pure
    # engine directly, unless `Pickler.dump` was replaced or rewired (the
    # engine turns every call down then, and the replacement runs).
    if Pickler.dump is _DUMP and _DUMP._func is _DUMP_FUNC:
        pickler._dump_pure(obj)
    else:
        pickler.dump(obj)


# What a subclass of `Pickler` must leave alone for the native engine to
# stand in for its `dump` (see `_native_dump`): every name the engine's
# classes define, and the hooks it looks up.
_PICKLER_HOOKS = (
    (frozenset(Pickler.__dict__) | frozenset(_Pickler.__dict__)
     | {"persistent_id", "reducer_override", "dispatch_table",
        "__getattribute__", "__getattr__", "__setattr__", "__slots__"})
    - {"__init__", "__module__", "__qualname__", "__doc__", "__dict__",
       "__weakref__", "__firstlineno__", "__static_attributes__",
       "__annotations__"})


class _StrictStack(list):
    """An unpickling stack whose underflows surface as the C
    accelerator's `UnpicklingError` instead of `IndexError`."""

    def pop(self, index=-1):
        try:
            return list.pop(self, index)
        except IndexError:
            raise UnpicklingError("unpickling stack underflow") from None

    def __getitem__(self, index):
        try:
            return list.__getitem__(self, index)
        except IndexError:
            raise UnpicklingError("unpickling stack underflow") from None


def _strict_load_mark(self):
    # `_Unpickler.load_mark` swaps in a *plain* list; keep the strict
    # container so later underflows on the new stack stay UnpicklingError.
    self.metastack.append(self.stack)
    self.stack = _StrictStack()
    self.append = self.stack.append


def _strict_load_frame(self):
    # The pure `_Unframer.load_frame` buffers whatever bytes are left
    # without checking the declared size; the C module notices a short
    # frame (test_truncated_data's b'\x95\x02\0\0\0\0\0\0\0' cases).
    frame_size, = _unpack('<Q', self.read(8))
    if frame_size > _sys.maxsize:
        raise ValueError("frame size > sys.maxsize: %d" % frame_size)
    self._unframer.load_frame(frame_size)
    frame = self._unframer.current_frame
    if frame is not None and frame.getbuffer().nbytes < frame_size:
        raise UnpicklingError("pickle exhausted before end of frame")


def _strict_load_list(self):
    # LIST appends the popped mark slice *itself* as the unpickled object;
    # every other mark consumer only reads from the slice (where the strict
    # container's UnpicklingError-on-underflow is wanted). Convert here so
    # `_StrictStack` never leaks into results. NB: `pop_mark` rebinds
    # `self.append`, so it must run before the append lookup — never
    # `self.append(list(self.pop_mark()))`.
    items = self.pop_mark()
    self.append(list(items))


def _strict_load_unicode(self):
    # Protocol-0 UNICODE is a line-reading opcode whose payload may
    # legitimately be empty (`V\n` is the empty string): C's
    # `load_unicode` checks `len < 1` where most line readers check
    # `len < 2`.
    data = self._raw_readline()
    if not data.endswith(b"\n"):
        raise UnpicklingError("pickle data was truncated")
    self.append(str(data[:-1], "raw-unicode-escape"))


def _strict_load_persid(self):
    # PERSID likewise allows an empty line: a falsy persistent id such
    # as "" is legal (C `load_persid` checks `len < 1`;
    # AbstractPersistentPicklerTests pickles "test_false_value" as pid "").
    data = self._raw_readline()
    if not data.endswith(b"\n"):
        raise UnpicklingError("pickle data was truncated")
    try:
        pid = data[:-1].decode("ascii")
    except UnicodeDecodeError:
        raise UnpicklingError(
            "persistent IDs in protocol 0 must be ASCII strings")
    self.append(self.persistent_load(pid))


class _Replay:
    """Bytes a native attempt took from an unpickler's file, served again
    ahead of the file's own reads; once they are spent the unframer
    reads the file directly again."""

    __slots__ = ("data", "pos", "unframer", "file_read", "file_readline")

    def __init__(self, data, unframer):
        self.data = data
        self.pos = 0
        self.unframer = unframer
        self.file_read = unframer.file_read
        self.file_readline = unframer.file_readline
        unframer.file_read = self.read
        unframer.file_readline = self.readline

    def _spent(self):
        unframer = self.unframer
        unframer.file_read = self.file_read
        unframer.file_readline = self.file_readline
        data = self.data
        rest = data[self.pos:]
        self.pos = len(data)
        return rest

    def read(self, n):
        pos = self.pos
        data = self.data
        end = pos + n
        if 0 <= n and end < len(data):
            self.pos = end
            return data[pos:end]
        rest = self._spent()
        if n < 0:
            return rest + self.file_read(n)
        if len(rest) == n:
            return rest
        return rest + self.file_read(n - len(rest))

    def readline(self):
        data = self.data
        pos = self.pos
        newline = b"\n" if isinstance(data, bytes) else "\n"
        i = data.find(newline, pos)
        if 0 <= i < len(data) - 1:
            self.pos = i + 1
            return data[pos:i + 1]
        rest = self._spent()
        if i >= 0:
            return rest
        return rest + self.file_readline()


class Unpickler(_Unpickler):
    """The accelerator Unpickler: the pure engine wrapped in the C
    module's error discipline (`Modules/_pickle.c`):

    * a truncated opcode argument raises
      `UnpicklingError("pickle data was truncated")` (C `bad_readline`),
      including text lines missing their newline or shorter than one
      character plus newline;
    * stack/metastack underflow on malformed opcode sequences raises
      `UnpicklingError("unpickling stack underflow")`;
    * a FRAME shorter than its declared size raises `UnpicklingError`;
    * running out of input *between* opcodes stays `EOFError` ("Ran out
      of input"), exactly like the C main loop.

    Everything else — `find_class` import errors, `UnicodeDecodeError`
    from bad module names, `ValueError` from bad protocol/extension
    codes, exceptions raised by reconstructed objects — propagates
    unchanged, as it does from the C implementation.

    Like the C object, an Unpickler mid-`load` rejects reentrant `load`
    / `__init__` calls with RuntimeError, and its `memo` attribute
    validates assignment (dict with non-negative integer keys).
    """

    _weavepy_active = False

    def __init__(self, file, *, fix_imports=True, encoding="ASCII",
                 errors="strict", buffers=None):
        if self._weavepy_active:
            raise RuntimeError(
                "Unpickler.__init__() called while a load is in progress")
        init = _Unpickler.__init__
        if init is not _UNPICKLER_INIT or init.__code__ is not _UNPICKLER_INIT_CODE:
            # (A replaced base initializer runs.)
            self._weavepy_file = None
            init(self, file, fix_imports=fix_imports, encoding=encoding,
                 errors=errors, buffers=buffers)
            return
        # `_Unpickler.__init__`, the fresh memo stored past its setter's
        # checks.
        self._buffers = iter(buffers) if buffers is not None else None
        self._file_readline = file.readline
        self._file_read = file.read
        # (The native engine takes a plain `BytesIO`'s bytes directly.)
        self._weavepy_file = file
        self._weavepy_memo = {}
        self.encoding = encoding
        self.errors = errors
        self.proto = 0
        self.fix_imports = fix_imports

    @property
    def memo(self):
        memo = self._weavepy_memo
        if type(memo) is list:
            # A natively decoded load's memo, in slot order.
            memo = self._weavepy_memo = dict(enumerate(memo))
        return memo

    @memo.setter
    def memo(self, value):
        # C `Unpickler_set_memo`: a dict (or another unpickler's memo
        # proxy, which materializes as a dict here) whose keys are
        # non-negative integers.
        if not isinstance(value, dict):
            raise TypeError("'memo' attribute must be a dict")
        for key in value:
            if not isinstance(key, int):
                raise TypeError("memo key must be integers")
            if key < 0:
                raise ValueError("memo key must be positive integers.")
        self._weavepy_memo = value

    def load(self):
        # Mirrors `_Unpickler.load` (which we can't call directly: the
        # opcode-fetch read must stay permissive while argument reads
        # turn strict).
        if self._weavepy_active:
            raise RuntimeError("Unpickler already in use by another load")
        prefix = None
        if _native_load is not None:
            # An unpickler as its constructor left it: the native engine
            # takes the pickle's bytes from the file, without passing its
            # end, and decodes them, leaving the memo for the next load;
            # or hands back the bytes it took, for the pure engine to go
            # on from.
            self._weavepy_active = True
            try:
                result = _native_load(self)
            finally:
                self._weavepy_active = False
            if type(result) is tuple:
                self._weavepy_memo = result[1]
                self.proto = result[2]
                return result[0]
            prefix = result
        if not hasattr(self, "_file_read"):
            raise UnpicklingError(
                "Unpickler.__init__() was not called by %s.__init__()"
                % (self.__class__.__name__,)
            )
        return self._load(prefix)

    def _load(self, prefix):
        # `load` by the pure engine; `prefix` holds what a native attempt
        # already read from the file.
        self._unframer = _Unframer(self._file_read, self._file_readline)
        if prefix:
            _Replay(prefix, self._unframer)
        raw_read = self._unframer.read
        raw_readline = self._unframer.readline

        def read(n):
            data = raw_read(n)
            if len(data) < n:
                raise UnpicklingError("pickle data was truncated")
            return data

        def readline():
            data = raw_readline()
            if len(data) < 2 or not data.endswith(b"\n"):
                raise UnpicklingError("pickle data was truncated")
            return data

        def readinto(buf):
            # The pure `_Unframer.readinto` silently accepts a short
            # fill; route through the strict read instead.
            data = read(len(buf))
            buf[:] = data
            return len(data)

        self.read = read
        self.readline = readline
        self.readinto = readinto
        self._raw_readline = raw_readline
        self.metastack = _StrictStack()
        self.stack = _StrictStack()
        self.append = self.stack.append
        self.proto = 0
        dispatch = self.dispatch
        key = b""
        self._weavepy_active = True
        try:
            while True:
                key = raw_read(1)
                if not key:
                    raise EOFError("Ran out of input")
                dispatch[key[0]](self)
        except _Stop as stopinst:
            return stopinst.value
        except KeyError:
            # C `load`'s default arm: an opcode the table doesn't hold.
            if key and key[0] not in dispatch:
                c = key[0]
                if 0x20 <= c <= 0x7e and c != 0x27 and c != 0x5c:
                    shown = chr(c)
                else:
                    shown = "\\x%02x" % c
                raise UnpicklingError(
                    "invalid load key, '%s'." % shown) from None
            raise
        finally:
            self._weavepy_active = False

    # A fresh dispatch table so the strict opcode variants apply without
    # disturbing `pickle._Unpickler`.
    dispatch = dict(_Unpickler.dispatch)
    dispatch[_MARK[0]] = _strict_load_mark
    dispatch[_FRAME[0]] = _strict_load_frame
    dispatch[_UNICODE[0]] = _strict_load_unicode
    dispatch[_PERSID[0]] = _strict_load_persid
    dispatch[_LIST[0]] = _strict_load_list


# A callable that does *not* implement the descriptor protocol, mirroring
# how a C-level `builtin_function_or_method` behaves as a class attribute:
# `class T: loads = _pickle.loads` must leave `T.loads` unbound
# (test_pickle's `CPickleTests` does exactly that with a class-body
# `from _pickle import dump, dumps, load, loads`). No class docstring —
# `__doc__` must stay a slot so each wrapper carries its function's doc.
class _BuiltinFunction:
    __slots__ = ("_func", "__name__", "__qualname__", "__doc__")

    def __init__(self, func):
        self._func = func
        self.__name__ = func.__name__
        self.__qualname__ = func.__qualname__
        self.__doc__ = func.__doc__

    @property
    def __module__(self):
        return "_pickle"

    def __call__(self, *args, **kwargs):
        return self._func(*args, **kwargs)

    def __repr__(self):
        return "<built-in function %s>" % (self.__name__,)


@_BuiltinFunction
def dump(obj, file, protocol=None, *, fix_imports=True, buffer_callback=None):
    Pickler(file, protocol, fix_imports=fix_imports,
            buffer_callback=buffer_callback).dump(obj)


def _dump_python(obj, file, protocol=None, *, fix_imports=True,
                 buffer_callback=None):
    # `dump` after the native engine declined the object.
    _dump_declined(Pickler(file, protocol, fix_imports=fix_imports,
                           buffer_callback=buffer_callback), obj)


@_BuiltinFunction
def dumps(obj, protocol=None, *, fix_imports=True, buffer_callback=None):
    if _native_dumps is not None:
        encoded = _native_dumps(obj, Pickler, protocol, fix_imports, buffer_callback)
        if encoded is not None:
            return encoded
    return _dumps_python(obj, protocol, fix_imports=fix_imports,
                         buffer_callback=buffer_callback)


def _dumps_python(obj, protocol=None, *, fix_imports=True, buffer_callback=None):
    f = _io.BytesIO()
    _dump_declined(Pickler(f, protocol, fix_imports=fix_imports,
                           buffer_callback=buffer_callback), obj)
    res = f.getvalue()
    assert isinstance(res, (bytes, bytearray))
    return res


@_BuiltinFunction
def load(file, *, fix_imports=True, encoding="ASCII", errors="strict",
         buffers=None):
    return Unpickler(file, fix_imports=fix_imports, buffers=buffers,
                     encoding=encoding, errors=errors).load()


def _load_rest(file, prefix, fix_imports, encoding, errors):
    # `load` after a native attempt took `prefix` from the file.
    return Unpickler(file, fix_imports=fix_imports, encoding=encoding,
                     errors=errors)._load(prefix)


@_BuiltinFunction
def loads(s, /, *, fix_imports=True, encoding="ASCII", errors="strict",
          buffers=None):
    if isinstance(s, str):
        raise TypeError("Can't load pickle from unicode string")
    if _native_loads is not None:
        decoded = _native_loads(s, Unpickler, fix_imports, encoding, errors, buffers)
        if decoded is not None:
            return decoded[0]
    return _loads_python(s, fix_imports=fix_imports, encoding=encoding,
                         errors=errors, buffers=buffers)


def _loads_python(s, /, *, fix_imports=True, encoding="ASCII", errors="strict",
                  buffers=None):
    if isinstance(s, str):
        raise TypeError("Can't load pickle from unicode string")
    file = _io.BytesIO(s)
    return Unpickler(file, fix_imports=fix_imports, buffers=buffers,
                     encoding=encoding, errors=errors).load()


try:
    from _weave_pickle import make_loads as _make_native_loads
    from _weave_pickle import make_dumps as _make_native_dumps
except ImportError:
    _native_loads = None
    _native_dumps = None
else:
    # The modules let the native engine check, for instances of plain
    # classes, the state that `save_global`, `find_class`, and the default
    # object reduction consult: `sys.modules`, `__import__`, the dispatch
    # table, the extension registry, and the helper functions themselves.
    import builtins as _builtins
    import copyreg as _copyreg
    _pickle_py = _sys.modules["pickle"]
    import _codecs
    _native_loads = _make_native_loads(
        Unpickler, _sys, _builtins, _pickle_py, _copyreg, _codecs)
    _native_dumps = _make_native_dumps(
        Pickler, _sys, _builtins, _pickle_py, _copyreg, _codecs)
    del _codecs
    del _builtins, _copyreg, _pickle_py
    # The pickler and unpickler objects' own entries to the engine.
    try:
        from _weave_pickle import make_lane as _make_lane
    except ImportError:
        pass
    else:
        if _native_dumps is not None:
            _native_dump = _make_lane("dump", _native_dumps, Pickler,
                                      tuple(_PICKLER_HOOKS), _PendingMemo)
        if _native_loads is not None:
            _native_load = _make_lane("load", _native_loads, Unpickler, ())
        del _make_lane
    # Built-in `dump`, `dumps`, `load` and `loads`, as CPython's are: the
    # native engine's calls run no Python frame, and the rest take the
    # functions above.
    try:
        from _weave_pickle import make_front as _make_front
    except ImportError:
        pass
    else:
        if _native_dumps is not None:
            _front = _make_front("dumps", _native_dumps, Pickler, dumps._func,
                                 _dumps_python)
            if _front is not None:
                _dumps_py, dumps = dumps, _front
            _front = _make_front("dump", _native_dumps, Pickler, dump._func,
                                 _dump_python, _write_encoded)
            if _front is not None:
                _dump_py, dump = dump, _front
        if _native_loads is not None:
            _front = _make_front("loads", _native_loads, Unpickler, loads._func,
                                 _loads_python)
            if _front is not None:
                _loads_py, loads = loads, _front
            _front = _make_front("load", _native_loads, Unpickler, load._func,
                                 _load_rest)
            if _front is not None:
                _load_py, load = load, _front
        _front = None
        del _make_front, _front

# Importing _pickle first initializes pickle while this module is incomplete.
# Its final accelerator import then falls back. Publish the completed entry
# points so both import orders expose the accelerator, as they do on CPython.
_pickle_module = _sys.modules.get("pickle")
if _pickle_module is not None:
    for _public_name in ("Pickler", "Unpickler", "dump", "dumps", "load", "loads"):
        setattr(_pickle_module, _public_name, globals()[_public_name])
    del _public_name
del _pickle_module
