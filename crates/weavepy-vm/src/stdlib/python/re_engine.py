#
# WeavePy: user-visible Pattern / Match objects for the re package.
#
# CPython implements `re.Pattern` and `re.Match` as C types inside the
# `_sre` extension. WeavePy declares them here as Python classes with
# `__slots__`, and `_sre.install` (at the end of this module) replaces
# their hot methods with native bodies that work on the slot storage.
# The natives serve exact `str`/`bytes` subjects with plain arguments;
# everything else calls the Python methods below, which remain the
# reference implementation. Patterns, matches and scanners are always
# built by `_sre` (`make_pattern`, `exec_match`), never by calling the
# classes.
#
# Behaviour (group semantics, greedy/lazy scanning, empty-match
# handling, split/sub/subn rules) follows CPython 3.13 exactly.

import sys
import _sre
from _operator import index as _index
from types import GenericAlias as _GenericAlias
from types import MappingProxyType as _MappingProxy
from . import _parser
from ._constants import error as PatternError

# Largest position the native core (and CPython's `Py_ssize_t` argument
# clinic) accepts; a `pos`/`endpos` beyond this is an OverflowError, not a
# silent clamp (`test_json.test_scanstring.test_overflow`).
_MAXSIZE = sys.maxsize

__all__ = ["Pattern", "Match", "compile_pattern"]

# exec() modes understood by the native core.
_MODE_SEARCH = 0
_MODE_MATCH = 1
_MODE_FULLMATCH = 2

# Cache of parsed replacement templates, keyed by (pattern handle, repl).
# Cleared by re.purge().
_template_cache = {}


def compile_pattern(pattern, flags, code, groups, groupindex, indexgroup):
    """Build a Pattern. Called by re._compiler.compile()."""
    # Issue 14260: a non-modifiable mapping, like CPython's C getter.
    return _sre.make_pattern(Pattern, pattern, flags, code, groups,
                             _MappingProxy(groupindex), indexgroup)


# Code-point length is O(n) for WeavePy's UTF-8 `str`, and regex-driven
# scanners (`json`'s pure-Python decoder, tokenizers, `finditer`) call
# match/search on the *same* subject at many advancing positions. Caching
# the most recent subject's length — identity-keyed, holding the object so a
# hit can never be stale — keeps a full scan O(n) instead of O(n^2). The
# cache is a single immutable tuple so concurrent threads can only miss,
# never observe a torn (wrong) value.
_len_cache = (None, 0)


def _subject_len(string):
    if type(string) is str:
        global _len_cache
        cache = _len_cache
        if string is cache[0]:
            return cache[1]
        n = len(string)
        _len_cache = (string, n)
        return n
    if isinstance(string, (str, bytes, bytearray)):
        return len(string)
    try:
        # (Any other buffer by its bytes, not its items.)
        return memoryview(string).nbytes
    except TypeError:
        # CPython `_sre` wording (test_re test_bug_40736).
        raise TypeError(
            "expected string or bytes-like object, got '%s'"
            % type(string).__name__
        ) from None


def _plain_slice(string, s, e):
    """Subject slice with CPython `_sre` getslice semantics: a binary
    subject that is not exactly `bytes` (bytearray, memoryview, bytes
    subclass) yields plain `bytes` — h11 parses headers out of a
    `bytearray` receive buffer and asserts the groups are `bytes`.
    """
    if not isinstance(string, (str, bytes, bytearray)):
        view = memoryview(string)
        if view.format != "B" or view.ndim != 1:
            view = view.cast("B")
        return bytes(view[s:e])
    piece = string[s:e]
    t = type(piece)
    if t is str or t is bytes:
        return piece
    if isinstance(piece, str):
        return str(piece)
    return bytes(piece)


def _clamp_span(string, pos, endpos):
    if pos is not None and type(pos) is not int:
        pos = _index(pos)
    if endpos is not None and type(endpos) is not int:
        endpos = _index(endpos)
    if pos is not None and not -_MAXSIZE - 1 <= pos <= _MAXSIZE:
        raise OverflowError("Python int too large to convert to C ssize_t")
    if endpos is not None and not -_MAXSIZE - 1 <= endpos <= _MAXSIZE:
        raise OverflowError("Python int too large to convert to C ssize_t")
    length = _subject_len(string)
    if pos is None:
        pos = 0
    if endpos is None:
        endpos = length
    if pos < 0:
        pos = 0
    elif pos > length:
        pos = length
    if endpos > length:
        endpos = length
    elif endpos < 0:
        endpos = 0
    return pos, endpos


class Pattern:
    __module__ = 're'

    # The native methods read these by position (see `_sre.install`).
    # `_code` is the compiled code's handle; `_indexgroup` maps a group
    # number to its name or None.
    __slots__ = ('_code', 'pattern', 'flags', 'groups', 'groupindex',
                 '_indexgroup', '__weakref__')

    # PEP 585: `re.Pattern[str]` / `re.Pattern[bytes]` yield a
    # `types.GenericAlias` (CPython exposes this on the C `Pattern` type).
    __class_getitem__ = classmethod(_GenericAlias)

    # CPython's C `re.Pattern` is final (no Py_TPFLAGS_BASETYPE);
    # subclassing must raise the canonical `best_base` TypeError.
    def __init_subclass__(cls, /, **kwargs):
        raise TypeError("type 're.Pattern' is not an acceptable base type")

    def __new__(cls, *args, **kwargs):
        raise TypeError("cannot create 're.Pattern' instances")

    # CPython `_sre` pattern rich compare (bpo-35966): equal iff the
    # pattern string/bytes and effective flags agree; hash must follow.
    def __eq__(self, other):
        if self is other:
            return True
        if not isinstance(other, Pattern):
            return NotImplemented
        return (
            type(self.pattern) is type(other.pattern)
            and self.pattern == other.pattern
            and self.flags == other.flags
        )

    def __ne__(self, other):
        r = self.__eq__(other)
        if r is NotImplemented:
            return r
        return not r

    def __hash__(self):
        return hash((Pattern, self.pattern, self.flags))

    # -- internal --------------------------------------------------------

    def _exec(self, string, pos, endpos, mode, must_advance, mpos=None):
        # CPython `_sre` rejects a str/bytes mismatch between the pattern and
        # the subject before matching (test_fnmatch.test_mix_bytes_str, plus
        # the analogous re tests). `self.pattern` is the original str/bytes,
        # or None for a `re.Scanner` pattern, which accepts either.
        if isinstance(self.pattern, str):
            if not isinstance(string, str):
                raise TypeError(
                    "cannot use a string pattern on a bytes-like object")
        elif self.pattern is not None and isinstance(string, str):
            raise TypeError(
                "cannot use a bytes pattern on a string-like object")
        # A Match reporting `mpos` (default `pos`) and `endpos`, or None.
        return _sre.exec_match(self, string, pos, endpos, mode,
                               1 if must_advance else 0,
                               pos if mpos is None else mpos)

    def _iter(self, string, pos, endpos, guard=None):
        # `guard` is a live buffer export pinning a mutable subject
        # (bytearray) for the iterator's lifetime — CPython's scanner
        # holds the buffer until exhaustion (test_re test_keep_buffer).
        try:
            pos, endpos = _clamp_span(string, pos, endpos)
            must_advance = False
            opos, oendpos = pos, endpos
            while pos <= endpos:
                m = self._exec(string, pos, endpos, _MODE_SEARCH,
                               must_advance, opos)
                if m is None:
                    break
                start, end = m._marks[0], m._marks[1]
                yield m
                must_advance = start == end
                pos = end
        finally:
            if guard is not None:
                guard.release()

    # -- public matching API --------------------------------------------

    def match(self, string, pos=0, endpos=None):
        p, e = _clamp_span(string, pos, endpos)
        return self._exec(string, p, e, _MODE_MATCH, False)

    def fullmatch(self, string, pos=0, endpos=None):
        p, e = _clamp_span(string, pos, endpos)
        return self._exec(string, p, e, _MODE_FULLMATCH, False)

    def search(self, string, pos=0, endpos=None):
        p, e = _clamp_span(string, pos, endpos)
        return self._exec(string, p, e, _MODE_SEARCH, False)

    def findall(self, string, pos=0, endpos=None):
        g = self.groups
        empty = _plain_slice(string, 0, 0)
        out = []
        for m in self._iter(string, pos, endpos):
            if g == 0:
                out.append(m.group(0))
            elif g == 1:
                v = m.group(1)
                out.append(v if v is not None else empty)
            else:
                row = []
                for i in range(1, g + 1):
                    v = m.group(i)
                    row.append(v if v is not None else empty)
                out.append(tuple(row))
        return out

    def finditer(self, string, pos=0, endpos=None):
        # Pin a mutable subject's buffer *eagerly* — before the lazy
        # generator first runs — so resizing the bytearray between
        # `finditer()` and the first `next()` raises BufferError just
        # like CPython's scanner (test_re test_keep_buffer).
        guard = memoryview(string) if isinstance(string, bytearray) else None
        return self._iter(string, pos, endpos, guard)

    def sub(self, repl, string, count=0):
        return self._subx(repl, string, count)[0]

    def subn(self, repl, string, count=0):
        return self._subx(repl, string, count)

    def _subx(self, repl, string, count):
        if type(count) is not int:
            count = _index(count)
        # CPython substitutes nothing for a negative count.
        if count < 0:
            count = 0
            limit = 0
        else:
            limit = None
        empty = _plain_slice(string, 0, 0)
        if callable(repl):
            filt = repl
        elif _is_literal(repl):
            # Like CPython, a replacement with no backslash is used as is,
            # without parsing it as a template.
            filt = lambda m, _l=repl: _l
        else:
            template = _compile_template(self, repl)
            if len(template) == 1 and not isinstance(template[0], int):
                # pure literal replacement
                literal = template[0]
                filt = lambda m, _l=literal: _l
            else:
                filt = lambda m, _t=template: _expand_template(_t, m)
        out = []
        n = 0
        last = 0
        pos = 0
        endpos = _subject_len(string)
        must_advance = False
        while pos <= endpos:
            if (count and n >= count) or limit == 0:
                break
            m = self._exec(string, pos, endpos, _MODE_SEARCH, must_advance, 0)
            if m is None:
                break
            start, end = m._marks[0], m._marks[1]
            out.append(_plain_slice(string, last, start))
            item = filt(m)
            # CPython skips a None replacement.
            if item is not None:
                out.append(item)
            last = end
            n += 1
            must_advance = start == end
            pos = end
        out.append(_plain_slice(string, last, endpos))
        return empty.join(out), n

    def split(self, string, maxsplit=0):
        if type(maxsplit) is not int:
            maxsplit = _index(maxsplit)
        if maxsplit < 0:
            return [string]
        g = self.groups
        out = []
        n = 0
        last = 0
        pos = 0
        endpos = _subject_len(string)
        must_advance = False
        while pos <= endpos:
            if maxsplit and n >= maxsplit:
                break
            m = self._exec(string, pos, endpos, _MODE_SEARCH, must_advance, 0)
            if m is None:
                break
            start, end = m._marks[0], m._marks[1]
            out.append(_plain_slice(string, last, start))
            for i in range(1, g + 1):
                out.append(m.group(i))
            last = end
            n += 1
            must_advance = start == end
            pos = end
        out.append(_plain_slice(string, last, endpos))
        return out

    def scanner(self, string, pos=0, endpos=None):
        return _Scanner(self, string, pos, endpos)

    # -- misc ------------------------------------------------------------

    def __repr__(self):
        s = repr(self.pattern)
        if len(s) > 200:
            s = s[:200]
        # Hide the implicit UNICODE flag (32) the way CPython does.
        flags = self.flags & ~32
        if flags:
            return "re.compile(%s, %s)" % (s, _flags_repr(self.flags))
        return "re.compile(%s)" % s

    def __copy__(self):
        return self

    def __deepcopy__(self, memo):
        return self

    @property
    def groupindex_proxy(self):
        return self.groupindex


# Bit -> name table for Pattern repr (matches CPython's RegexFlag names).
_FLAG_NAMES = [
    (256, 're.ASCII'),
    (2, 're.IGNORECASE'),
    (4, 're.LOCALE'),
    (8, 're.MULTILINE'),
    (16, 're.DOTALL'),
    (64, 're.VERBOSE'),
    (128, 're.DEBUG'),
]


def _flags_repr(flags):
    # Hide the implicit UNICODE flag (32) the way CPython does.
    flags &= ~32
    parts = []
    for bit, name in _FLAG_NAMES:
        if flags & bit:
            parts.append(name)
            flags &= ~bit
    if flags:
        parts.append(hex(flags))
    if not parts:
        return '0'
    return '|'.join(parts)


class Match:
    __module__ = 're'

    # The native methods read these by position (see `_sre.install`).
    # `_marks` holds the match span, then each group's span, with -1 for a
    # group that did not take part; `_lastindex` is -1 for none.
    __slots__ = ('re', 'string', 'pos', 'endpos', '_marks', '_lastindex')

    # PEP 585: `re.Match[str]` / `re.Match[bytes]` yield a `types.GenericAlias`.
    __class_getitem__ = classmethod(_GenericAlias)

    # CPython's C `re.Match` is final (no Py_TPFLAGS_BASETYPE);
    # subclassing must raise the canonical `best_base` TypeError.
    def __init_subclass__(cls, /, **kwargs):
        raise TypeError("type 're.Match' is not an acceptable base type")

    def __new__(cls, *args, **kwargs):
        raise TypeError("cannot create 're.Match' instances")

    # -- group span helpers ---------------------------------------------

    def _span_of(self, idx):
        i = idx * 2
        return (self._marks[i], self._marks[i + 1])

    def _index(self, group):
        if isinstance(group, int) or (not isinstance(group, str) and hasattr(group, '__index__')):
            idx = int(group)
        else:
            try:
                idx = self.re.groupindex[group]
            except KeyError:
                raise IndexError("no such group") from None
        if not 0 <= idx <= self.re.groups:
            raise IndexError("no such group")
        return idx

    def _getslice(self, idx, default):
        s, e = self._span_of(idx)
        if s < 0 or e < 0:
            return default
        return _plain_slice(self.string, s, e)

    # -- public API ------------------------------------------------------

    def group(self, *args):
        if not args:
            return self._getslice(0, None)
        if len(args) == 1:
            return self._getslice(self._index(args[0]), None)
        return tuple(self._getslice(self._index(g), None) for g in args)

    def __getitem__(self, group):
        return self._getslice(self._index(group), None)

    def groups(self, default=None):
        return tuple(self._getslice(i, default)
                     for i in range(1, self.re.groups + 1))

    def groupdict(self, default=None):
        result = {}
        for name, idx in self.re.groupindex.items():
            result[name] = self._getslice(idx, default)
        return result

    def start(self, group=0):
        return self._span_of(self._index(group))[0]

    def end(self, group=0):
        return self._span_of(self._index(group))[1]

    def span(self, group=0):
        return self._span_of(self._index(group))

    @property
    def regs(self):
        return tuple(self._span_of(i) for i in range(self.re.groups + 1))

    @property
    def lastindex(self):
        li = self._lastindex
        return None if li < 0 else li

    @property
    def lastgroup(self):
        li = self.lastindex
        if li is None:
            return None
        try:
            return self.re._indexgroup[li]
        except (IndexError, TypeError):
            return None

    def expand(self, template):
        # (The parsed template by the cache `sub` keeps, as CPython's
        # `expand` goes through `re._compile_template`.)
        return _expand_template(_compile_template(self.re, template), self)

    def __copy__(self):
        return self

    def __deepcopy__(self, memo):
        return self

    def __repr__(self):
        start, end = self._marks[0], self._marks[1]
        text = _plain_slice(self.string, start, end)
        return "<re.Match object; span=(%d, %d), match=%r>" % (
            start, end, text)


# CPython's Pattern/Match are C static types whose `tp_name` carries the
# dotted module prefix; `tp_name`-based error text ("'re.Pattern' object
# is not callable") prints it, and tests match on that exact string.
__weavepy_set_tp_name__(Pattern, "re.Pattern")
__weavepy_set_tp_name__(Match, "re.Match")


class SRE_Scanner:
    """The scanner `finditer` and `Pattern.scanner` return for an exact
    `str` or `bytes` subject. Built by `_sre` only; `match`, `search` and
    the iterator protocol are native (see `_sre.install`)."""

    __module__ = '_sre'
    __slots__ = ('pattern', '_string', '_start', '_pos', '_endpos',
                 '_must_advance')

    def __new__(cls, *args, **kwargs):
        raise TypeError("cannot create '_sre.SRE_Scanner' instances")

    def __init_subclass__(cls, /, **kwargs):
        raise TypeError(
            "type '_sre.SRE_Scanner' is not an acceptable base type")


class _Scanner:
    def __init__(self, pattern, string, pos, endpos):
        self.pattern = pattern
        self._string = string
        self._pos, self._endpos = _clamp_span(string, pos, endpos)
        self._opos = self._pos
        self._oendpos = self._endpos
        self._must_advance = False

    def match(self):
        return self._run(_MODE_MATCH)

    def search(self):
        return self._run(_MODE_SEARCH)

    def _run(self, mode):
        if self._pos > self._endpos:
            return None
        m = _sre.exec_match(self.pattern, self._string, self._pos,
                            self._endpos, mode,
                            1 if self._must_advance else 0, self._opos)
        if m is None:
            # Exhausted, like CPython's scanner.
            self._pos = self._endpos + 1
            return None
        start, end = m._marks[0], m._marks[1]
        self._must_advance = start == end
        self._pos = end
        return m


# ---------------------------------------------------------------------------
# Replacement-template handling
# ---------------------------------------------------------------------------

def _is_literal(repl):
    """Whether `repl` is a str or bytes-like object with no backslash
    (CPython's `pattern_subx` check)."""
    if isinstance(repl, str):
        return str.find(repl, '\\') < 0
    try:
        return b'\\' not in memoryview(repl).tobytes()
    except TypeError:
        return False


def _compile_template(pattern, repl):
    try:
        key = (pattern._code, repl)
        return _template_cache[key]
    except KeyError:
        pass
    except TypeError:
        # Unhashable replacement (bytearray, memoryview): parse
        # per-call, matching CPython's uncached buffer path.
        return _parser.parse_template(repl, pattern)
    template = _parser.parse_template(repl, pattern)
    if len(_template_cache) >= 512:
        _template_cache.clear()
    _template_cache[key] = template
    return template


def _expand_template(template, match):
    # `template` is the flat list returned by _parser.parse_template:
    # literals (str/bytes) interleaved with integer group references.
    empty = _plain_slice(match.string, 0, 0)
    parts = []
    for item in template:
        if isinstance(item, int):
            g = match.group(item)
            parts.append(g if g is not None else empty)
        else:
            parts.append(item)
    return empty.join(parts)


def clear_template_cache():
    _template_cache.clear()
    _sre.clear_templates(Pattern)


_sre.install(Pattern, Match, SRE_Scanner, _compile_template)
