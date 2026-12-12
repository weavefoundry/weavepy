"""Public surface of the `struct` module (RFC 0019).

The heavy lifting lives in the Rust-backed `_struct` module; this
file re-exports the free functions and provides the user-visible
``Struct`` class plus the ``error`` exception type that CPython's
public API surfaces.
"""

import operator as _operator

import _struct as _impl


class error(Exception):
    """Raised when packing or unpacking fails."""


_INT_CODES = frozenset("bBhHiIlLqQnNP")
_FLOAT_CODES = frozenset("fde")
# 3.14: C `float complex` / `double complex`.
_COMPLEX_CODES = frozenset("FD")

# Values the Rust core handles directly (including its own native
# `__index__`/`__float__` coercions for numeric scalars). Only exotic
# objects — e.g. something whose `__bool__` raises for a `?` code —
# need the Python-level pre-coercion loop. Skipping it for all-
# primitive calls keeps `struct.pack` off `zipfile`'s hot path.
_PRIMITIVES = (int, float, complex, bytes, bytearray, str, memoryview)


def _needs_coercion(values):
    for v in values:
        if not isinstance(v, _PRIMITIVES):
            return True
    return False


def _coerce_values(fmt, values):
    """Coerce each argument through the protocol its format code implies.

    The Rust ``_struct`` core only sees concrete ``int``/``float``/``bool``
    objects, but CPython's ``struct`` runs ``__index__`` on integer codes,
    ``__float__`` on float codes, and ``__bool__`` on ``?`` (so e.g. an
    object whose ``__bool__`` raises propagates that exception). Mirror
    that here, where we have interpreter access.
    """
    try:
        codes = _impl._value_codes(fmt)
    except ValueError as e:
        raise error(str(e)) from None
    if len(codes) != len(values):
        # Let the core raise the canonical "pack expected N items" error.
        return values
    out = []
    for code, v in zip(codes, values):
        if code in _INT_CODES:
            if isinstance(v, bool):
                out.append(int(v))
            elif isinstance(v, int):
                out.append(v)
            else:
                try:
                    out.append(_operator.index(v))
                except (TypeError, AttributeError):
                    raise error("required argument is not an integer") from None
        elif code in _FLOAT_CODES:
            if isinstance(v, float):
                out.append(v)
            else:
                try:
                    out.append(float(v))
                except (TypeError, ValueError):
                    raise error("required argument is not a float") from None
        elif code in _COMPLEX_CODES:
            if isinstance(v, (complex, float, int)):
                out.append(v)
            else:
                # `PyComplex_AsCComplex`: __complex__, then the float
                # protocol (__float__ / __index__).
                try:
                    out.append(complex(v))
                except (TypeError, ValueError):
                    raise error("required argument is not a complex") from None
        elif code == "?":
            out.append(bool(v))
        else:
            out.append(v)
    return out


def _readable(buffer):
    """Return a bytes-like view of `buffer` the Rust core understands.

    The `_struct` core reads `bytes`/`bytearray`/`memoryview` directly. Any
    other object implementing the buffer protocol (notably `array.array`)
    is surfaced through its `tobytes()` export — CPython accepts any
    buffer-protocol object here, and this is the slice of that protocol we
    can reach from the frozen wrapper (test_struct.test_unpack_with_buffer).
    """
    if type(buffer) in (bytes, bytearray, memoryview):
        return buffer
    # (A subclass instance's bytes through a view, which the core reads.)
    if isinstance(buffer, (bytes, bytearray, memoryview)):
        return memoryview(buffer)
    tobytes = getattr(buffer, "tobytes", None)
    if callable(tobytes):
        return tobytes()
    # Let the core raise the canonical "a bytes-like object is required".
    return buffer


# The public signatures below mirror CPython's `_struct` text signatures
# exactly (parameter names and positional-only markers): `inspect.signature`
# on these functions must agree with the C originals — torch._dynamo's
# `substitute_in_graph` polyfills for `struct.pack`/`struct.unpack` verify
# the match at import time (RFC 0076 WS5).


def calcsize(format, /):
    try:
        return _impl.calcsize(format)
    except ValueError as e:
        raise error(str(e)) from None


# The public `calcsize` answers a `str` format natively and calls the
# function above for anything else (and every error).
if hasattr(_impl, "_native_calcsize"):
    calcsize = _impl._native_calcsize(calcsize)


def _format_error(e, buffer):
    """The `struct.error` for the core's `ValueError` `e`, unless `buffer`
    is a released view: that refusal is the view's own `ValueError`."""
    if isinstance(buffer, memoryview):
        try:
            buffer.nbytes
        except ValueError:
            return e
    return error(str(e))


def unpack(format, buffer, /):
    try:
        # (`bytes`, the common buffer, goes straight to the core.)
        if type(buffer) is bytes:
            return _impl.unpack(format, buffer)
        return _impl.unpack(format, _readable(buffer))
    except ValueError as e:
        raise _format_error(e, buffer) from None


def unpack_from(format, /, buffer, offset=0):
    try:
        if type(buffer) is bytes:
            return _impl.unpack_from(format, buffer, offset)
        return _impl.unpack_from(format, _readable(buffer), offset)
    except ValueError as e:
        raise _format_error(e, buffer) from None


def pack(format, /, *v):
    try:
        # Plain values pack at once; anything else is coerced first.
        packed = _impl._pack_plain(format, *v)
        if packed is not None:
            return packed
        if _needs_coercion(v):
            v = _coerce_values(format, v)
        return _impl.pack(format, *v)
    except ValueError as e:
        raise error(str(e)) from None


# The public `pack` packs plain values natively and calls the function
# above for anything else (coercions, and every error).
pack = _impl._native_pack(pack)

# Likewise `unpack`: a `bytes` buffer is read natively; anything else
# (another buffer, every error) goes through the function above.
unpack = _impl._native_unpack(unpack)

# And `unpack_from`: a `bytes`, `bytearray` or `memoryview` buffer with a
# plain offset is read where its bytes are.
unpack_from = _impl._native_unpack_from(unpack_from)


def _writable(buffer):
    """Resolve `buffer` to a read-write target the Rust core can pack into.

    CPython's `pack_into` requires a writable buffer-protocol object. We
    accept `bytearray` and writable `memoryview` directly, take any other
    buffer-protocol object (e.g. `array.array`) through `memoryview()`, and
    reject read-only / non-buffer arguments with `TypeError`
    (test_struct.test_pack_into).
    """
    if isinstance(buffer, bytearray):
        return buffer
    if isinstance(buffer, memoryview):
        if buffer.readonly:
            raise TypeError("cannot modify read-only memory")
        # `pack_into` needs a C-contiguous target; a strided view such as
        # `mv[::2]` can't be written through (CPython's buffer request with
        # `PyBUF_WRITABLE` fails on it). test_struct.test_pack_into asserts a
        # TypeError here.
        if not buffer.contiguous:
            raise TypeError(
                "memoryview: underlying buffer is not C-contiguous"
            )
        return buffer
    if isinstance(buffer, (bytes, str)):
        raise TypeError(
            "argument must be a read-write bytes-like object, not "
            + type(buffer).__name__
        )
    mv = memoryview(buffer)  # raises TypeError if no buffer protocol
    if mv.readonly:
        raise TypeError("argument must be a read-write bytes-like object")
    return mv


def pack_into(format, buffer, offset, /, *v):
    target = _writable(buffer)
    if _needs_coercion(v):
        v = _coerce_values(format, v)
    try:
        return _impl.pack_into(format, target, offset, *v)
    except ValueError as e:
        raise error(str(e)) from None


# `pack_into` writes plain numbers into a `bytearray` or a writable
# `memoryview` natively; anything else goes through the function above.
pack_into = _impl._native_pack_into(pack_into)


class unpack_iterator:
    """Iterator returned by `iter_unpack` / `Struct.iter_unpack`.

    Mirrors CPython's `unpack_iterator` C type: it can't be constructed
    directly from Python, it yields one tuple per `size`-byte chunk, and
    `__length_hint__` reports the number of chunks still to come (so
    `operator.length_hint` and list-preallocation behave as CPython's do —
    test_struct.test_length_hint / test_uninstantiable).
    """

    __slots__ = ("_fmt", "_buffer", "_size", "_offset", "_len")

    def __new__(cls, *args, **kwargs):
        raise TypeError("cannot create 'unpack_iterator' instances")

    def __iter__(self):
        return self

    def __next__(self):
        if self._offset >= self._len:
            # (The buffer's export ends with the iteration.)
            self._buffer = b""
            raise StopIteration
        result = unpack_from(self._fmt, self._buffer, self._offset)
        self._offset += self._size
        return result

    def __length_hint__(self):
        return (self._len - self._offset) // self._size


# The iterator's step, and its end, are native (CPython's is a C type);
# anything unusual is the method above.
if hasattr(_impl, "_unpack_iterator_methods"):
    for _owner, _name, _method in _impl._unpack_iterator_methods(unpack_iterator):
        setattr(_owner, _name, _method)
    del _owner, _name, _method


def _make_unpack_iterator(fmt, buffer, size):
    # CPython validates the buffer length up front (a `struct.error` is
    # raised by `iter_unpack` itself, not lazily on the first `next()`),
    # and rejects a zero-width format outright.
    if size == 0:
        raise error("cannot iteratively unpack with a struct of length 0")
    buffer = _readable(buffer)
    # (A non-buffer, `str` above all, is refused here, as CPython's
    # `iter_unpack` refuses it, not at the first step.)
    if not isinstance(buffer, (bytes, bytearray, memoryview)):
        raise TypeError(
            f"a bytes-like object is required, not '{type(buffer).__name__}'"
        )
    if len(buffer) % size != 0:
        raise error(
            "iterative unpacking requires a buffer of a multiple of "
            f"{size} bytes"
        )
    # A `bytearray` is held through a view, an export that keeps it from
    # being resized until the iteration ends, as CPython's iterator holds
    # its buffer.
    if type(buffer) is bytearray:
        buffer = memoryview(buffer)
    # Bypass the guard `__new__` to build the (otherwise unconstructable)
    # iterator, exactly as the C type does internally.
    it = object.__new__(unpack_iterator)
    it._fmt = fmt
    it._buffer = buffer
    it._size = size
    it._offset = 0
    it._len = len(buffer)
    return it


def iter_unpack(format, buffer, /):
    """Iterate over `buffer` in `calcsize(format)` chunks."""
    return _make_unpack_iterator(format, buffer, calcsize(format))


# A `bytes` or `bytearray` buffer's iterator is built natively; anything
# else is the function above.
if hasattr(_impl, "_native_iter_unpack"):
    iter_unpack = _impl._native_iter_unpack(iter_unpack, unpack_iterator)


def _clearcache():
    """Clear the internal format cache.

    CPython's ``_struct`` memoizes compiled ``Struct`` objects and exposes
    this hook to flush them (``test.libregrtest``'s ``clear_caches`` calls
    it between tests). WeavePy's native core keeps the compiled formats,
    which this flushes.
    """
    _impl._clearcache()


class Struct:
    """Pre-compiled binary format. Mirrors `struct.Struct`."""

    # A `Struct` created via `__new__` alone (no `__init__`) is
    # "half-initialized": CPython's C type leaves `s_format == NULL` and
    # `s_size == -1`, and every operation raises `RuntimeError` until
    # `__init__` runs. (Class-level defaults, which `__init__` shadows,
    # rather than a `__new__` storing them in each instance.)
    _fmt = None
    size = -1

    def __init__(self, fmt):
        # CPython encodes the format to a C string, so a non-ASCII format
        # (e.g. a lone surrogate) raises UnicodeEncodeError, and an invalid
        # but ASCII format raises struct.error. Both must be detected
        # *before* we mutate `self`, so a failed re-`__init__` leaves the
        # previously-compiled format intact (test_Struct_reinitialization).
        if type(fmt) is str and fmt.isascii():
            pass
        elif isinstance(fmt, str):
            fmt.encode("ascii")  # validates encodability; may raise UnicodeEncodeError
        elif isinstance(fmt, (bytes, bytearray)):
            fmt = bytes(fmt).decode("ascii")
        size = calcsize(fmt)
        self._fmt = fmt
        self.size = size

    def _ensure_initialized(self):
        if self._fmt is None:
            raise RuntimeError("Struct object is not initialized")

    @property
    def format(self):
        self._ensure_initialized()
        return self._fmt

    def pack(self, *values):
        fmt = self._fmt
        if fmt is None:
            raise RuntimeError("Struct object is not initialized")
        try:
            packed = _impl._pack_plain(fmt, *values)
        except ValueError as e:
            raise error(str(e)) from None
        if packed is None:
            return pack(fmt, *values)
        return packed

    def unpack(self, buffer):
        fmt = self._fmt
        if fmt is None:
            raise RuntimeError("Struct object is not initialized")
        if type(buffer) is bytes:
            try:
                return _impl.unpack(fmt, buffer)
            except ValueError as e:
                raise error(str(e)) from None
        return unpack(fmt, buffer)

    def pack_into(self, buffer, offset, *values):
        self._ensure_initialized()
        return pack_into(self._fmt, buffer, offset, *values)

    def unpack_from(self, buffer, offset=0):
        self._ensure_initialized()
        return unpack_from(self._fmt, buffer, offset)

    def iter_unpack(self, buffer):
        self._ensure_initialized()
        return _make_unpack_iterator(self._fmt, buffer, self.size)

    def __repr__(self):
        self._ensure_initialized()
        return f"Struct({self._fmt!r})"

    def __sizeof__(self):
        self._ensure_initialized()
        return object.__sizeof__(self)


# CPython's `Struct` is a C type: serve the exact class's `pack` and
# `unpack` natively (the methods above stay the fallback for every other
# shape, errors included).
if hasattr(_impl, "_install_struct"):
    _impl._install_struct(Struct)


def _new_struct(fmt):
    return Struct(fmt)


__all__ = [
    "error",
    "calcsize",
    "pack",
    "unpack",
    "pack_into",
    "unpack_from",
    "iter_unpack",
    "Struct",
]
