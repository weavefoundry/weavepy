"""Internal helpers for the legacy sequence-iteration protocol.

`_SeqIter` is WeavePy's equivalent of CPython's built-in ``iterator``
type (``seqiterobject``): the object ``iter(obj)`` returns when *obj*
defines ``__getitem__`` but not ``__iter__``. It drives the sequence
**lazily** — calling ``obj[0]``, ``obj[1]``, … on demand and stopping at
the first ``IndexError`` — so an unbounded sequence (``__getitem__`` that
never raises) iterates forever instead of hanging at construction, and
side effects happen one element at a time exactly as CPython does.

It also implements the pickling protocol (``__reduce__`` /
``__setstate__``, with the CPython negative-index clamp) and
``__length_hint__`` so the standard library's iterator tests behave.
"""


async def _anext_with_default(awaitable, default):
    """Back the two-argument ``anext(aiter, default)`` builtin.

    The VM hands us the already-resolved ``__anext__`` awaitable; we
    return ``default`` when the async iterator is exhausted, matching
    CPython's ``anext`` C wrapper.
    """
    try:
        return await awaitable
    except StopAsyncIteration:
        return default


def _builtin_iter():
    """Fetch ``iter`` from the live ``builtins`` *module* namespace.

    Mirrors CPython's ``_PyEval_GetBuiltin(&_Py_ID(iter))``, which the C
    seq/callable iterator ``__reduce__`` calls *before* reading the
    iterator's state. Going through the module dict (rather than the
    bare ``iter`` global) means a user who has shadowed ``builtins.iter``
    with a hash-colliding custom key sees that key's ``__eq__`` fire here
    — the exact side-effect ordering test_iter's gh-101765 reproducer
    depends on. Falls back to the plain global if anything goes wrong.
    """
    try:
        import builtins
        return builtins.__dict__["iter"]
    except (KeyError, ImportError):
        return iter


class _SeqIter:
    __slots__ = ("_seq", "_index")

    def __init__(self, seq):
        self._seq = seq
        self._index = 0

    def __iter__(self):
        return self

    def __next__(self):
        seq = self._seq
        if seq is None:
            raise StopIteration
        try:
            item = seq[self._index]
        except (IndexError, StopIteration):
            # Exhausted: drop the sequence reference so a resurrected
            # iterator stays exhausted (matches CPython's seqiterobject,
            # which clears it_seq on both IndexError and StopIteration).
            self._seq = None
            raise StopIteration
        self._index += 1
        return item

    def __length_hint__(self):
        seq = self._seq
        if seq is None:
            return 0
        try:
            length = len(seq)
        except TypeError:
            return 0
        hint = length - self._index
        return hint if hint > 0 else 0

    def __reduce__(self):
        # Resolve `iter` first: the lookup can run user code that exhausts
        # us (gh-101765), so read `self._seq` only afterwards.
        _iter = _builtin_iter()
        if self._seq is None:
            # Exhausted iterator pickles as an empty one.
            return (_iter, ((),))
        return (_iter, (self._seq,), self._index)

    def __setstate__(self, state):
        # CPython clamps a negative resume index to 0.
        if state < 0:
            state = 0
        self._index = state


class _ReversedIter:
    """Lazy ``reversed(seq)`` over a user sequence — CPython's
    ``reversedobject``.

    Holds the *live* sequence and a descending cursor; ``__len__`` is
    consulted once at construction and again by ``__length_hint__``
    (test_enumerate.TestReversed.test_len relies on the second, live
    call — a ``__len__`` that starts raising must propagate).
    """

    __slots__ = ("_seq", "_index")

    def __init__(self, seq):
        self._seq = seq
        self._index = len(seq) - 1

    def __iter__(self):
        return self

    def __next__(self):
        seq = self._seq
        index = self._index
        if seq is None or index < 0:
            self._seq = None
            raise StopIteration
        try:
            item = seq[index]
        except (IndexError, StopIteration):
            # CPython's reversedobject clears it_seq on both.
            self._seq = None
            raise StopIteration
        self._index = index - 1
        return item

    def __length_hint__(self):
        # CPython `reversed___length_hint___impl`: a detached iterator
        # hints 0; otherwise re-measure the live sequence (errors from
        # its `__len__` propagate) and clamp to the remaining span.
        if self._seq is None:
            return 0
        position = self._index + 1
        if len(self._seq) < position:
            return 0
        return position

    def __reduce__(self):
        if self._seq is None:
            return (reversed, ([],))
        return (reversed, (self._seq,), self._index)

    def __setstate__(self, state):
        # CPython's `reversed_setstate`: an exhausted iterator ignores the
        # state; a live one clamps it to the sequence's span.
        seq = self._seq
        if seq is not None:
            last = len(seq) - 1
            if state < -1:
                state = -1
            elif state > last:
                state = last
            self._index = state
