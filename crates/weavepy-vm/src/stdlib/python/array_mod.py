"""``array`` — efficient arrays of numeric values.

Byte-backed implementation: the array's contents live in a single
``bytearray`` (``self._buf``) holding the packed items, exactly like
CPython's C ``arrayobject``. Element access packs/unpacks through
``struct`` on demand. Backing the storage with real bytes (rather than a
Python list) is what makes the PEP 688 buffer protocol *write-through*:
``memoryview(a)`` and ``a.__buffer__(...)`` expose ``self._buf`` directly,
so ``f.readinto(a)`` and ``struct.pack_into(a, ...)`` mutate the array in
place (``test_array``/``test_io.test_readinto_array``).
"""

import struct as _struct
import sys as _sys

import _struct as _struct_core
from _collections import deque as _deque


__all__ = ['array', 'ArrayType', 'typecodes', '_array_reconstructor']


typecodes = 'bBuwhHiIlLqQfd'

# Unicode-valued typecodes: their items are length-1 ``str`` code points,
# not numbers. ``'u'`` is the legacy ``wchar_t`` array (deprecated since
# 3.3, warning since 3.13); ``'w'`` is the Py_UCS4 array added in 3.13.
_UNICODE_TYPECODES = ('u', 'w')

def _buffer_address(buf):
    # (The first call imports the native and puts it in this function's
    # place, so later calls go straight to it.)
    global _buffer_address
    import _ctypes_native
    _buffer_address = _ctypes_native.addressof_buffer
    return _buffer_address(buf)


# The codec reading a unicode array's buffer, by item size, in this
# machine's byte order.
_UNIT_CODECS = {
    2: 'utf-16-le' if _sys.byteorder == 'little' else 'utf-16-be',
    4: 'utf-32-le' if _sys.byteorder == 'little' else 'utf-32-be',
}

# ``'u'`` stores C ``wchar_t``: 2 bytes on Windows, 4 everywhere else.
_WCHAR_SIZE = 2 if _sys.platform == 'win32' else 4

# Map type code -> (struct format, item size).
_TYPECODES = {
    'b': ('b', 1),
    'B': ('B', 1),
    'u': ('H' if _WCHAR_SIZE == 2 else 'I', _WCHAR_SIZE),
    'w': ('I', 4),
    'h': ('h', 2),
    'H': ('H', 2),
    'i': ('i', 4),
    'I': ('I', 4),
    # C `long` is platform-sized (8 bytes on LP64) — ctypes'
    # test_int_from_address overlays c_long on array('l') storage.
    'l': ('l', _struct.calcsize('l')),
    'L': ('L', _struct.calcsize('L')),
    'q': ('q', 8),
    'Q': ('Q', 8),
    'f': ('f', 4),
    'd': ('d', 8),
}

_INT_TYPECODES = 'bBhHiIlLqQ'
_FLOAT_TYPECODES = 'fd'

# Inclusive (min, max) per integer typecode, derived from the struct
# format's signedness and width — assignment outside raises OverflowError
# exactly like CPython's per-type setters.
_INT_RANGES = {}
for _tc in _INT_TYPECODES:
    _f, _size = _TYPECODES[_tc]
    if _f.islower():
        _INT_RANGES[_tc] = (-(1 << (8 * _size - 1)), (1 << (8 * _size - 1)) - 1)
    else:
        _INT_RANGES[_tc] = (0, (1 << (8 * _size)) - 1)
del _tc, _f, _size

_MISSING = object()

# The built-in containers besides `list`, whose iteration runs no code.
_PLAIN = frozenset({
    list, tuple, range, set, frozenset, dict, type({}.keys()),
    type({}.values()), type({}.items()), _deque,
})

# What an item is, per typecode: 0 an int (within `_lo.._hi`), 1 a float,
# 2 a one-character str. The item methods test this small int instead of
# searching the typecode strings.
_KIND_INT, _KIND_FLOAT, _KIND_CHAR = 0, 1, 2
_KINDS = {}
for _tc in _INT_TYPECODES:
    _KINDS[_tc] = _KIND_INT
for _tc in _FLOAT_TYPECODES:
    _KINDS[_tc] = _KIND_FLOAT
for _tc in _UNICODE_TYPECODES:
    _KINDS[_tc] = _KIND_CHAR
del _tc

_unpack_from = _struct.unpack_from
_pack_into = _struct.pack_into
_struct_pack = _struct.pack
try:
    from _struct import _all_exact
except ImportError:
    def _all_exact(seq, want):
        for v in seq:
            if type(v) is not want:
                return False
        return True
_struct_unpack = _struct.unpack
_range_error = _struct_core._array_range_error
# Raises BufferError while a view of an array's bytes keeps their number.
_check_resize = _struct_core._array_check_resize
_struct_error = _struct.error


def _setup(self, typecode):
    fmt, size = _TYPECODES[typecode]
    self._typecode = typecode
    self._fmt = fmt
    self._itemsize = size
    self._kind = _KINDS[typecode]
    self._lo, self._hi = _INT_RANGES.get(typecode, (0, 0))
    self._buf = bytearray()


def _make_array(typecode):
    """Internal bare constructor: no typecode re-validation and — key for
    'u' — no re-firing of the DeprecationWarning on every slice/repeat."""
    self = object.__new__(array)
    _setup(self, typecode)
    return self


def _like(src, buf):
    """A new array of `src`'s type code over `buf`: its fields copied, not
    looked up again (slices, sums, repeats and copies)."""
    out = _object_new(array)
    out._typecode = src._typecode
    out._fmt = src._fmt
    out._itemsize = src._itemsize
    out._kind = src._kind
    out._lo = src._lo
    out._hi = src._hi
    out._buf = buf
    return out


_object_new = object.__new__


def _values(self):
    """Every stored value in one unpacking: a tuple of numbers (a unicode
    array's are code points)."""
    buf = self._buf
    n = len(buf) // self._itemsize
    if not n:
        return ()
    return _struct_unpack('%d%s' % (n, self._fmt), buf)


class _array_iterator:
    """CPython's ``arrayiterator``: index-based, so an iterator that never
    saw a failed ``next()`` picks up items appended later; one that raised
    StopIteration drops its array reference and stays exhausted
    (test_array.test_exhausted_iterator / gh-128961)."""

    __slots__ = ('_ao', '_index')

    def __init__(self, ao):
        self._ao = ao
        self._index = 0

    def __iter__(self):
        return self

    def __next__(self):
        ao = self._ao
        if ao is None:
            raise StopIteration
        i = self._index
        buf = ao._buf
        off = i * ao._itemsize
        if off < len(buf):
            self._index = i + 1
            value = _unpack_from(ao._fmt, buf, off)[0]
            if ao._kind == _KIND_CHAR:
                return chr(value)
            return value
        self._ao = None
        raise StopIteration

    def __reduce__(self):
        if self._ao is not None:
            return (iter, (self._ao,), self._index)
        # Exhausted: unpickles to an iterator over an empty tuple
        # (CPython `Py_BuildValue("N(())", iter)`).
        return (iter, ((),))

    def __setstate__(self, state):
        if self._ao is not None:
            index = state.__index__()
            size = len(self._ao)
            if index < 0:
                index = 0
            elif index > size:
                index = size
            self._index = index


# (CPython's type is `arrayiterator`.)
_array_iterator.__name__ = _array_iterator.__qualname__ = 'arrayiterator'


class array:
    # CPython's array is a fixed C struct: instances have no __dict__
    # (subclasses without __slots__ regain one), and typecode/itemsize
    # are read-only getsets.
    __slots__ = ('_typecode', '_fmt', '_itemsize', '_buf', '_kind', '_lo',
                 '_hi', '__weakref__')

    # The C type carries Py_TPFLAGS_SEQUENCE, so `case [..]:` patterns
    # match arrays (PEP 634); WeavePy's VM reads the flag off this private
    # marker (the same key ABCMeta stows __abc_tpflags__ under).
    _abc_collection_flags = 1 << 5  # Py_TPFLAGS_SEQUENCE

    def __class_getitem__(cls, item):
        # CPython's C `array.array` exposes `__class_getitem__ =
        # Py_GenericAlias` (test_genericalias generic_types sweep).
        import types

        return types.GenericAlias(cls, item)

    def __new__(cls, typecode=_MISSING, initializer=_MISSING, /, *rest, **kwargs):
        if typecode is _MISSING:
            raise TypeError(
                "array() takes at least 1 argument (0 given)"
            )
        if rest:
            raise TypeError(
                "array() takes at most 2 arguments (%d given)" % (2 + len(rest))
            )
        # CPython rejects keywords only for the exact base type; subclasses
        # route extra keywords to their own __init__ (SF bug #1486663).
        if kwargs and cls is array:
            raise TypeError("array.array() takes no keyword arguments")
        if not isinstance(typecode, str) or len(typecode) != 1:
            raise TypeError(
                "array() argument 1 must be a unicode character, not %s"
                % type(typecode).__name__
            )
        if typecode not in _TYPECODES:
            raise ValueError(
                "bad typecode (must be b, B, u, w, h, H, i, I, l, L, q, Q, f or d)"
            )
        if typecode == 'u':
            import warnings

            warnings.warn(
                "The 'u' type code is deprecated and "
                "will be removed in Python 3.16",
                DeprecationWarning,
                stacklevel=2,
            )
        self = object.__new__(cls)
        _setup(self, typecode)
        if initializer is _MISSING:
            return self
        if typecode in _UNICODE_TYPECODES:
            if isinstance(initializer, str):
                self.fromunicode(initializer)
            elif isinstance(initializer, array) and \
                    initializer._typecode in _UNICODE_TYPECODES:
                for ch in initializer:
                    self.append(ch)
            elif isinstance(initializer, (bytes, bytearray)):
                self.frombytes(bytes(initializer))
            else:
                for item in initializer:
                    self.append(item)
        else:
            # The common initializers by their exact type, ahead of the
            # ladder of `isinstance` checks: bytes (as `frombytes` takes
            # them), a list, an array of the same type code.
            kind = type(initializer)
            if kind is bytes:
                if len(initializer) % self._itemsize:
                    raise ValueError('bytes length not a multiple of item size')
                self._buf = bytearray(initializer)
                return self
            if kind is list:
                self.fromlist(initializer)
                return self
            if kind is array and initializer._typecode == typecode:
                self._buf = bytearray(initializer._buf)
                return self
            if isinstance(initializer, str):
                raise TypeError(
                    "cannot use a str to initialize an array with typecode '%s'"
                    % typecode
                )
            if isinstance(initializer, array) and \
                    initializer._typecode in _UNICODE_TYPECODES:
                raise TypeError(
                    "cannot use a unicode array to initialize an array with "
                    "typecode '%s'" % typecode
                )
            if isinstance(initializer, (bytes, bytearray)):
                self.frombytes(bytes(initializer))
            elif isinstance(initializer, array):
                if initializer._typecode == typecode:
                    self._buf[:] = initializer._buf
                elif kind is array:
                    self.fromlist(initializer.tolist())
                else:
                    for v in initializer:
                        self.append(v)
            elif type(initializer) is list:
                # (Packed at once when every item is plain.)
                self.fromlist(initializer)
            elif kind in _PLAIN:
                self.fromlist(list(initializer))
            else:
                for item in initializer:
                    self.append(item)
        return self

    def __init__(self, *args, **kwargs):
        # Construction happens entirely in __new__ (like the C type);
        # `array.array.__init__(self)` from subclasses is a no-op.
        pass

    # -- read-only metadata (CPython getsets) -----------------------------

    @property
    def typecode(self):
        return self._typecode

    @property
    def itemsize(self):
        return self._itemsize

    # -- internal pack/unpack helpers ------------------------------------

    def _coerce(self, value):
        """Validate + convert one item, with CPython's error discipline:
        TypeError for wrong types (float into an int array, non-str into a
        unicode array), OverflowError for out-of-range integers."""
        tc = self._typecode
        if tc in _UNICODE_TYPECODES:
            if not isinstance(value, str) or len(value) != 1:
                raise TypeError(
                    'array item must be a unicode character, not %s'
                    % ('a string of length %d' % len(value)
                       if isinstance(value, str) else type(value).__name__)
                )
            return value
        if tc in _INT_TYPECODES:
            if not isinstance(value, int):
                index = getattr(type(value), '__index__', None)
                if index is None:
                    raise TypeError(
                        "'%s' object cannot be interpreted as an integer"
                        % type(value).__name__
                    )
                value = index(value)
                if not isinstance(value, int):
                    raise TypeError('__index__ returned non-int')
            lo, hi = _INT_RANGES[tc]
            if not lo <= value <= hi:
                _range_error(tc, int(value))
            return value
        # float typecodes
        if isinstance(value, float):
            return value
        if isinstance(value, int):
            return float(value)
        tofloat = getattr(type(value), '__float__', None)
        if tofloat is None:
            toindex = getattr(type(value), '__index__', None)
            if toindex is not None:
                return float(toindex(value))
            raise TypeError(
                'must be real number, not %s' % type(value).__name__
            )
        value = tofloat(value)
        if not isinstance(value, float):
            raise TypeError('__float__ returned non-float')
        return value

    def _pack(self, value):
        value = self._coerce(value)
        if self._typecode in _UNICODE_TYPECODES:
            return _struct.pack(self._fmt, ord(value))
        if self._fmt == 'f':
            # (One too large for a C float is infinite there.)
            try:
                return _struct.pack('f', value)
            except OverflowError:
                return _struct.pack('f', value * float('inf'))
        return _struct.pack(self._fmt, value)

    def _unpack(self, index):
        off = index * self._itemsize
        value = _struct.unpack_from(self._fmt, self._buf, off)[0]
        if self._typecode in _UNICODE_TYPECODES:
            return chr(value)
        return value

    def _whole_index(self, index):
        """A subscript as an int that C can index with."""
        if not isinstance(index, int):
            toindex = getattr(type(index), '__index__', None)
            if toindex is None:
                raise TypeError('array indices must be integers')
            index = toindex(index)
        if not -0x8000000000000000 <= index <= 0x7fffffffffffffff:
            raise IndexError("cannot fit 'int' into an index-sized integer")
        return index

    def _normalize_index(self, index, words='array index out of range'):
        index = self._whole_index(index)
        n = len(self)
        if index < 0:
            index += n
        if index < 0 or index >= n:
            raise IndexError(words)
        return index

    # -- mutating sequence API ------------------------------------------

    def append(self, value):
        # A plain int in range, or a float, packs directly; anything else
        # (and any value the packing refuses) takes the full conversion,
        # which raises what CPython's setters raise.
        kind = self._kind
        if kind == _KIND_INT:
            if type(value) is int and self._lo <= value <= self._hi:
                self._buf += _struct_pack(self._fmt, value)
                return
        elif kind == _KIND_FLOAT and type(value) is float:
            try:
                packed = _struct_pack(self._fmt, value)
            except (OverflowError, _struct_error):
                packed = None
            if packed is not None:
                _check_resize(self._buf)
                self._buf += packed
                return
        packed = self._pack(value)
        _check_resize(self._buf)
        self._buf += packed

    def extend(self, iterable):
        if isinstance(iterable, array):
            if iterable._typecode != self._typecode:
                raise TypeError(
                    "can only extend with array of same kind"
                )
            _check_resize(self._buf)
            self._buf += iterable._buf
            return
        if type(iterable) in _PLAIN and self._kind != _KIND_CHAR:
            # (Iterating these runs no code: the items at once, or where
            # one doesn't fit, one by one up to that.)
            items = list(iterable)
            try:
                self.fromlist(items)
                return
            except (TypeError, OverflowError):
                iterable = items
        for v in iterable:
            self.append(v)

    def insert(self, index, value):
        packed = self._pack(value)
        if not isinstance(index, int):
            index = index.__index__()
        n = len(self)
        if index < 0:
            index += n
            if index < 0:
                index = 0
        elif index > n:
            index = n
        off = index * self._itemsize
        _check_resize(self._buf)
        self._buf[off:off] = packed

    def pop(self, index=-1):
        if len(self) == 0:
            raise IndexError('pop from empty array')
        if not hasattr(type(index), '__index__'):
            raise TypeError(
                "'%s' object cannot be interpreted as an integer"
                % type(index).__name__
            )
        index = self._normalize_index(index, 'pop index out of range')
        value = self._unpack(index)
        off = index * self._itemsize
        _check_resize(self._buf)
        del self._buf[off:off + self._itemsize]
        return value

    def remove(self, value):
        try:
            idx = self.index(value)
        except ValueError:
            raise ValueError('array.remove(x): x not in array') from None
        off = idx * self._itemsize
        _check_resize(self._buf)
        del self._buf[off:off + self._itemsize]

    def clear(self):
        _check_resize(self._buf)
        del self._buf[:]

    def reverse(self):
        buf = self._buf
        size = self._itemsize
        if size == 1:
            buf.reverse()
            return
        # (The items as whole chunks, last first, written back in place.)
        self._buf[:] = b''.join(
            [bytes(buf[off:off + size])
             for off in range(len(buf) - size, -1, -size)]
        )

    def byteswap(self):
        # Reverse the byte order of every item in place. CPython supports this
        # for 1/2/4/8-byte items only (RuntimeError otherwise); it's how code
        # reading big-endian binary data flips it to native order
        # (`datetimetester`'s tzfile `ZoneInfo.fromfile`).
        size = self._itemsize
        if size not in (1, 2, 4, 8):
            raise RuntimeError("don't know how to byteswap this array type")
        _struct_core._byteswap(self._buf, size)

    # -- non-mutating queries -------------------------------------------

    def count(self, value):
        return self.tolist().count(value)

    def index(self, value, *args):
        # Support optional start/stop like list.index.
        n = len(self)
        start = 0
        stop = n
        if args:
            start = args[0].__index__()
            if start < 0:
                start = max(n + start, 0)
            if len(args) > 1:
                stop = args[1].__index__()
                if stop < 0:
                    stop += n
                stop = min(stop, n)
        if type(value) is float and value != value:
            # (Each item read is an object of its own, which no NaN equals.)
            raise ValueError('array.index(x): x not in array')
        try:
            return self.tolist().index(value, start, max(stop, 0))
        except ValueError:
            raise ValueError('array.index(x): x not in array') from None

    def tolist(self):
        values = _values(self)
        if self._kind == _KIND_CHAR:
            return [chr(v) for v in values]
        return list(values)

    def buffer_info(self):
        # CPython returns the real data pointer — ctypes tests build
        # `c_int.from_address(a.buffer_info()[0])` on it.
        return (_buffer_address(self._buf), len(self))

    # -- bytes / file / unicode conversions -----------------------------

    def frombytes(self, blob):
        if isinstance(blob, (bytes, bytearray)):
            data = bytes(blob)
        elif isinstance(blob, str):
            raise TypeError("a bytes-like object is required, not 'str'")
        else:
            try:
                data = bytes(memoryview(blob))
            except TypeError:
                raise TypeError(
                    "a bytes-like object is required, not '%s'"
                    % type(blob).__name__
                ) from None
        if len(data) % self._itemsize:
            raise ValueError('bytes length not a multiple of item size')
        _check_resize(self._buf)
        self._buf += data

    def tobytes(self):
        return bytes(self._buf)

    def fromlist(self, seq):
        if not isinstance(seq, list):
            raise TypeError('arg must be list')
        # Plain ints (or floats) pack in one call; an item of another type
        # or out of range leaves the list to the item-by-item conversion
        # below, which raises what CPython's setters raise.
        n = len(seq)
        kind = self._kind
        if n and kind != _KIND_CHAR and (
                _all_exact(seq, int)
                or kind == _KIND_FLOAT and _all_exact(seq, float)):
            try:
                packed = _struct_pack('%d%s' % (n, self._fmt), *seq)
            except (OverflowError, _struct_error):
                packed = None
            if packed is not None:
                _check_resize(self._buf)
                self._buf += packed
                return
        # All-or-nothing: pack into a scratch buffer first.
        scratch = bytearray()
        for v in seq:
            scratch += self._pack(v)
        _check_resize(self._buf)
        self._buf += scratch

    def fromfile(self, fp, n):
        need = n * self._itemsize
        data = fp.read(need)
        if len(data) < need:
            self.frombytes(data[:len(data) - len(data) % self._itemsize])
            raise EOFError("read() didn't return enough bytes")
        self.frombytes(data)

    def tofile(self, fp):
        fp.write(self.tobytes())

    def fromunicode(self, s):
        if self._typecode not in _UNICODE_TYPECODES:
            raise ValueError("fromunicode() may only be called on "
                             "unicode type arrays")
        if not isinstance(s, str):
            raise TypeError(
                'fromunicode() argument must be str, not %s'
                % type(s).__name__
            )
        # (A character above U+FFFF takes two items where they have two
        # bytes, as on Windows.)
        self._buf += s.encode(_UNIT_CODECS[self._itemsize], "surrogatepass")

    def tounicode(self):
        if self._typecode not in _UNICODE_TYPECODES:
            raise ValueError("tounicode() may only be called on "
                             "unicode type arrays")
        # One decode of the whole buffer: strict UTF-32 for 'w', as
        # CPython's (a surrogate or a code point past U+10FFFF raises
        # UnicodeDecodeError); 'u' keeps surrogates, and a code point out
        # of range takes the per-item path, which raises ValueError.
        codec = _UNIT_CODECS[self._itemsize]
        if self._typecode == 'w':
            return self._buf.decode(codec)
        try:
            return self._buf.decode(codec, "surrogatepass")
        except UnicodeDecodeError:
            return self._tounicode_items()

    def _tounicode_items(self):
        # (Apart, so tounicode() itself keeps no cell for the generator.)
        return ''.join(self._unpack(i) for i in range(len(self)))

    # -- PEP 688 buffer protocol ----------------------------------------

    def __buffer__(self, flags):
        # Expose the live storage so consumers read/write *through* to the
        # array (CPython's C-level buffer export). ``self._buf`` is the
        # array's own bytearray, so ``memoryview(self._buf)`` shares it.
        # CPython's export carries the array's item format —
        # ``memoryview(array('i', ...))`` has format 'i'/itemsize 4
        # (test_memoryview's Array* classes) — so cast the byte view to the
        # typecode when the view layer supports it ('u'/'w' fall back raw).
        mv = memoryview(self._buf)
        try:
            return mv.cast(self._typecode)
        except (ValueError, TypeError):
            # 'u'/'w' are real CPython export formats that `cast` refuses
            # (struct doesn't know them). Retype the raw view so the format
            # survives — comparisons must see 'u', not 'B'
            # (test_buffer.test_memoryview_compare_special_cases_…_u_type_code).
            try:
                return mv._weavepy_with_format(self._typecode, self._itemsize)
            except (AttributeError, ValueError, TypeError):
                return mv

    # -- container protocol ---------------------------------------------

    def __len__(self):
        return len(self._buf) // self._itemsize

    def __iter__(self):
        return _array_iterator(self)

    def __getitem__(self, key):
        if type(key) is int:
            buf = self._buf
            size = self._itemsize
            n = len(buf) // size
            if key < 0:
                key += n
            if 0 <= key < n:
                value = _unpack_from(self._fmt, buf, key * size)[0]
                if self._kind == _KIND_CHAR:
                    return chr(value)
                return value
            if not -0x8000000000000000 + n <= key <= 0x7fffffffffffffff:
                raise IndexError("cannot fit 'int' into an index-sized integer")
            raise IndexError('array index out of range')
        if isinstance(key, slice):
            size = self._itemsize
            buf = self._buf
            start, stop, step = key.indices(len(buf) // size)
            if step == 1:
                # (A run of items is a run of bytes.)
                return _like(self, buf[start * size:stop * size] if stop > start else bytearray())
            chunks = [buf[i * size:(i + 1) * size] for i in range(start, stop, step)]
            return _like(self, bytearray(b''.join(chunks)))
        return self._unpack(self._normalize_index(key))

    def __setitem__(self, key, value):
        size = self._itemsize
        if type(key) is int:
            # A plain int in range, or a float, is written where it goes;
            # anything else takes the full conversion below.
            kind = self._kind
            if (type(value) is int and kind == _KIND_INT
                    and self._lo <= value <= self._hi) or (
                    type(value) is float and kind == _KIND_FLOAT):
                buf = self._buf
                n = len(buf) // size
                index = key + n if key < 0 else key
                if 0 <= index < n:
                    try:
                        _pack_into(self._fmt, buf, index * size, value)
                        return
                    except (OverflowError, _struct_error):
                        pass
        elif isinstance(key, slice):
            if not isinstance(value, array):
                raise TypeError(
                    'can only assign array (not "%s") to array slice'
                    % type(value).__name__
                )
            if value._typecode != self._typecode:
                raise TypeError("bad argument type for built-in operation")
            start, stop, step = key.indices(len(self))
            places = range(start, stop, step)
            data = value._buf
            if not data or len(data) != len(places) * size:
                _check_resize(self._buf)
            if step == 1:
                # (A run of items is a run of bytes; a bytearray stored into
                # itself is copied first.)
                self._buf[start * size:max(stop, start) * size] = data
            elif not data:
                # (As CPython's: an empty array takes the items away.)
                del self[key]
            elif len(data) != len(places) * size:
                raise ValueError(
                    "attempt to assign array of size %d to extended "
                    "slice of size %d" % (len(data) // size, len(places))
                )
            else:
                data = bytes(data)
                for n, i in enumerate(places):
                    self._buf[i * size:(i + 1) * size] = \
                        data[n * size:(n + 1) * size]
            return
        # The index is checked before the value is converted and again after:
        # the value's __index__/__float__ can mutate the array (gh-142555),
        # and a shrunken one raises IndexError rather than writing out of
        # bounds.
        key = self._whole_index(key)
        self._normalize_index(key, 'array assignment index out of range')
        packed = self._pack(value)
        index = self._normalize_index(key, 'array assignment index out of range')
        self._buf[index * size:(index + 1) * size] = packed

    def __delitem__(self, key):
        size = self._itemsize
        if isinstance(key, slice):
            start, stop, step = key.indices(len(self))
            _check_resize(self._buf)
            if step == 1:
                # (A run of items is a run of bytes.)
                if stop > start:
                    del self._buf[start * size:stop * size]
                return
            indices = list(range(start, stop, step))
            for i in sorted(indices, reverse=True):
                del self._buf[i * size:(i + 1) * size]
            return
        index = self._normalize_index(key, 'array assignment index out of range')
        _check_resize(self._buf)
        del self._buf[index * size:(index + 1) * size]

    def __contains__(self, value):
        return value in self.tolist()

    def __add__(self, other):
        if not isinstance(other, array) or other._typecode != self._typecode:
            raise TypeError("can only append array (not \"%s\") to array"
                            % type(other).__name__)
        return _like(self, bytearray(self._buf) + other._buf)

    def __iadd__(self, other):
        if not isinstance(other, array) or other._typecode != self._typecode:
            if isinstance(other, array):
                raise TypeError("can only extend with array of same kind")
            raise TypeError('can only extend array with array (not "%s")'
                            % type(other).__name__)
        _check_resize(self._buf)
        self._buf += other._buf
        return self

    def _repeat_count(self, n):
        if not isinstance(n, int):
            index = getattr(type(n), '__index__', None)
            if index is None:
                raise TypeError(
                    "can't multiply sequence by non-int of type '%s'"
                    % type(n).__name__
                )
            n = index(n)
        return max(n, 0)

    def __mul__(self, n):
        n = self._repeat_count(n)
        out = _make_array(self._typecode)
        try:
            out._buf = bytearray(self._buf) * n
        except (OverflowError, MemoryError):
            # CPython's repeat allocates count*itemsize and reports
            # MemoryError when that exceeds the address space.
            raise MemoryError from None
        return out

    __rmul__ = __mul__

    def __imul__(self, n):
        n = self._repeat_count(n)
        if self._buf and n != 1:
            _check_resize(self._buf)
        try:
            self._buf *= n
        except (OverflowError, MemoryError):
            raise MemoryError from None
        return self

    def __repr__(self):
        if not len(self):
            return "array('%s')" % self._typecode
        if self._typecode in _UNICODE_TYPECODES:
            return "array('%s', %r)" % (self._typecode, self.tounicode())
        return "array('%s', %r)" % (self._typecode, self.tolist())

    def __eq__(self, other):
        if not isinstance(other, array):
            return NotImplemented
        return self.tolist() == other.tolist()

    def __ne__(self, other):
        result = self.__eq__(other)
        if result is NotImplemented:
            return result
        return not result

    def __lt__(self, other):
        if not isinstance(other, array):
            return NotImplemented
        return self.tolist() < other.tolist()

    def __le__(self, other):
        if not isinstance(other, array):
            return NotImplemented
        return self.tolist() <= other.tolist()

    def __gt__(self, other):
        if not isinstance(other, array):
            return NotImplemented
        return self.tolist() > other.tolist()

    def __ge__(self, other):
        if not isinstance(other, array):
            return NotImplemented
        return self.tolist() >= other.tolist()

    # -- pickling (array_reduce_ex) -------------------------------------

    def __reduce_ex__(self, protocol):
        # CPython protocol>=3 pickles arrays through `_array_reconstructor`
        # over the raw bytes + a machine-format code (portable across
        # boxes); older protocols fall back to a list-based reduction.
        # The third element carries the instance __dict__ so subclass
        # attributes survive (test_array.test_pickle's `a.x`).
        state = getattr(self, '__dict__', None)
        if protocol >= 3:
            return (
                _array_reconstructor,
                (type(self), self._typecode,
                 _machine_format_code(self._typecode), self.tobytes()),
                state,
            )
        # Portable fallback: reconstruct via (typecode, list).
        if self._typecode in _UNICODE_TYPECODES:
            initializer = self.tounicode()
        else:
            initializer = self.tolist()
        return (type(self), (self._typecode, initializer), state)

    def __copy__(self):
        return _like(self, bytearray(self._buf))

    def __deepcopy__(self, memo):
        return self.__copy__()


ArrayType = array


# Machine-format codes from CPython's `arraymodule.c` `machine_format_code`
# enum: (struct format with explicit endianness, item size). Used by
# `_array_reconstructor` so a pickle made on one box reloads on another.
_MACHINE_FORMATS = {
    0:  ('<B', 1),   # UNSIGNED_INT8
    1:  ('<b', 1),   # SIGNED_INT8
    2:  ('<H', 2),   # UNSIGNED_INT16_LE
    3:  ('>H', 2),   # UNSIGNED_INT16_BE
    4:  ('<h', 2),   # SIGNED_INT16_LE
    5:  ('>h', 2),   # SIGNED_INT16_BE
    6:  ('<I', 4),   # UNSIGNED_INT32_LE
    7:  ('>I', 4),   # UNSIGNED_INT32_BE
    8:  ('<i', 4),   # SIGNED_INT32_LE
    9:  ('>i', 4),   # SIGNED_INT32_BE
    10: ('<Q', 8),   # UNSIGNED_INT64_LE
    11: ('>Q', 8),   # UNSIGNED_INT64_BE
    12: ('<q', 8),   # SIGNED_INT64_LE
    13: ('>q', 8),   # SIGNED_INT64_BE
    14: ('<f', 4),   # IEEE_754_FLOAT_LE
    15: ('>f', 4),   # IEEE_754_FLOAT_BE
    16: ('<d', 8),   # IEEE_754_DOUBLE_LE
    17: ('>d', 8),   # IEEE_754_DOUBLE_BE
    18: ('utf-16-le', 2),  # UTF16_LE
    19: ('utf-16-be', 2),  # UTF16_BE
    20: ('utf-32-le', 4),  # UTF32_LE
    21: ('utf-32-be', 4),  # UTF32_BE
}

# Per-typecode machine format on this little-endian build. 'l'/'L' and
# 'u' are platform-sized, so their codes follow the actual widths.
_TYPECODE_TO_MFC = {
    'b': 1, 'B': 0,
    'h': 4, 'H': 2,
    'i': 8, 'I': 6,
    'l': 12 if _TYPECODES['l'][1] == 8 else 8,
    'L': 10 if _TYPECODES['L'][1] == 8 else 6,
    'q': 12, 'Q': 10,
    'f': 14, 'd': 16,
    'u': 20 if _WCHAR_SIZE == 4 else 18,
    'w': 20,  # UTF32_LE (Py_UCS4, 4 bytes)
}


def _machine_format_code(typecode):
    return _TYPECODE_TO_MFC[typecode]


def _array_reconstructor(arraytype, typecode, mformat_code, items):
    """Rebuild an array pickled by `array.__reduce_ex__` (CPython parity)."""
    if not isinstance(arraytype, type):
        raise TypeError("first argument must be a type object, not %s"
                        % type(arraytype).__name__)
    if not issubclass(arraytype, array):
        raise TypeError("%r is not a subtype of array.array" % arraytype)
    if not isinstance(typecode, str) or len(typecode) != 1:
        raise TypeError("second argument must be a unicode character")
    if not isinstance(mformat_code, int) or isinstance(mformat_code, bool):
        raise TypeError("third argument must be int, not %s"
                        % type(mformat_code).__name__)
    if not isinstance(items, bytes):
        raise TypeError("fourth argument should be bytes, not %s"
                        % type(items).__name__)
    if typecode not in _TYPECODES:
        raise ValueError(
            "bad typecode (must be b, B, u, w, h, H, i, I, l, L, q, Q, f or d)"
        )
    if mformat_code not in _MACHINE_FORMATS:
        raise ValueError("third argument must be a valid machine format code.")
    # (Made by this module's own `__new__`, whatever a subclass defines,
    # as CPython's `make_array` does.)
    make = array.__new__
    if mformat_code == _TYPECODE_TO_MFC[typecode]:
        # The items as this machine holds them.
        return make(arraytype, typecode, items)
    fmt, size = _MACHINE_FORMATS[mformat_code]
    if fmt[1] not in 'fdt':
        # (Ints from another kind of machine: the last code whose items are
        # of that size and sign here.)
        for code in _INT_TYPECODES:
            if _TYPECODES[code][1] == size and code.islower() == fmt[1].islower():
                typecode = code
    a = make(arraytype, typecode)
    if mformat_code in (18, 19, 20, 21):
        a.fromunicode(items.decode(fmt))
        return a
    if len(items) % size:
        raise ValueError("bytes length not a multiple of item size")
    values = list(_struct.unpack('%s%d%s' % (fmt[0], len(items) // size, fmt[1]),
                                 items))
    if typecode in _UNICODE_TYPECODES:
        for v in values:
            a.append(chr(v))
    else:
        a.fromlist(values)
    return a


# CPython's C module registers itself on import (array_modexec):
# `issubclass(array.array, collections.abc.MutableSequence)` is True.
try:
    from collections.abc import MutableSequence as _MutableSequence

    _MutableSequence.register(array)
    del _MutableSequence
except ImportError:
    pass


# The item methods and the iterator's step are served natively for plain
# indexes and values (CPython's array is a C type); each calls the method
# above that it replaces for everything else.
if hasattr(_struct_core, '_array_methods'):
    for _owner, _name, _method in _struct_core._array_methods(array, _array_iterator):
        setattr(_owner, _name, _method)
    del _owner, _name, _method
