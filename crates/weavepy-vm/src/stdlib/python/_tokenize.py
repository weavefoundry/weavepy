"""_tokenize — WeavePy's port of CPython's C accelerator (RFC 0052).

CPython's ``_tokenize.TokenizerIter`` drives the readline flavour of the
pegen tokenizer lazily. WeavePy's native lexer port lives in the
``_tokenize_core`` builtin, which hands over the tokens of a line (or of
the lines a token spans) at a time, reading each only when a token needs
it; this shim yields them one by one and raises any tokenization error
where CPython does, after the tokens that precede it.
"""

import sys

import _tokenize_core

__all__ = ["TokenizerIter"]


class TokenizerIter:
    """Iterator of raw token 5-tuples over a readline callable.

    Mirrors ``_tokenize.TokenizerIter(readline, *, extra_tokens,
    encoding='utf-8')``: with an *encoding*, ``readline()`` must return
    bytes (decoded per line, like ``tok_readline_string``); without one
    it must return str. ``StopIteration`` or an empty line signals EOF.
    """

    def __init__(self, readline, /, *, extra_tokens, encoding=None):
        self._readline = readline
        self._encoding = encoding
        self._step = _tokenize_core.tokenizer(bool(extra_tokens))
        self._tokens = ()
        self._index = 0
        self._error = None

    def __iter__(self):
        return self

    def __next__(self):
        index = self._index
        tokens = self._tokens
        if index < len(tokens):
            self._index = index + 1
            return tokens[index]
        if self._error is None:
            self._tokens = ()
            tokens, self._error = self._step(self._readline, self._encoding)
            if tokens:
                self._tokens = tokens
                self._index = 1
                return tokens[0]
        if self._error is not None:
            kind, msg, lineno, offset, text, end_lineno, end_offset = self._error
            self._error = None
            if kind == "indent":
                exc_type = IndentationError
            elif kind == "tab":
                exc_type = TabError
            else:
                exc_type = SyntaxError
            if text is None:
                # The bare-location E_EOF flavour
                # (PyErr_SyntaxLocationObject): no source text attached.
                exc = exc_type(msg)
                exc.filename = "<string>"
                exc.lineno = lineno
                exc.offset = offset
                raise exc
            raise exc_type(
                msg, ("<string>", lineno, offset, text, end_lineno, end_offset)
            )
        raise StopIteration("EOF")


if not sys._is_gil_enabled():
    # Threads that share an iterator take turns, as CPython's do: a step
    # hands over a line's tokens, and two steps at once would lose some.
    from _thread import RLock

    def _in_turn(init, step):
        def __init__(self, readline, /, *, extra_tokens, encoding=None):
            self._turn = RLock()
            init(self, readline, extra_tokens=extra_tokens, encoding=encoding)

        def __next__(self):
            with self._turn:
                return step(self)

        return __init__, __next__

    TokenizerIter.__init__, TokenizerIter.__next__ = _in_turn(
        TokenizerIter.__init__, TokenizerIter.__next__
    )
    del _in_turn
