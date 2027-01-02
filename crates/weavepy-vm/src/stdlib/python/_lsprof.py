"""WeavePy `_lsprof` — the deterministic-profiler core behind `cProfile`.

CPython implements this in C (`Modules/_lsprof.c`) as a `sys.monitoring`
tool whose callbacks aggregate per-code-object call counts and timings.
WeavePy's profiler registers as the same tool. While it keeps time by
itself, the VM hands the events to the native accounting in
`_weave_lsprof`; with a timer of the caller's, they come to the callbacks
below, which reproduce `_lsprof`'s entry/subentry accounting, recursion
tracking, and user-object normalization. (As C code would, this file's
functions fire no events of their own.)

The observable surface matches `_lsprof`:

- ``Profiler(timer=None, timeunit=0.0, subcalls=True, builtins=True)``
- ``enable(subcalls=True, builtins=True)`` / ``disable()`` / ``clear()``
- ``getstats()`` -> list of ``profiler_entry`` rows, whose ``calls``
  fields are lists of ``profiler_subentry`` rows.
"""

import sys as _sys
import _weave_lsprof
import types as _types
import operator as _operator
from collections import namedtuple as _namedtuple

__all__ = ["Profiler", "profiler_entry", "profiler_subentry"]

profiler_entry = _namedtuple(
    "profiler_entry",
    ["code", "callcount", "reccallcount", "totaltime", "inlinetime", "calls"],
)
profiler_subentry = _namedtuple(
    "profiler_subentry",
    ["code", "callcount", "reccallcount", "totaltime", "inlinetime"],
)


def _report_unraisable(exc, obj):
    """CPython's `PyErr_WriteUnraisable(pObj)`: route a swallowed
    exception through `sys.unraisablehook` (object = the profiler,
    no err_msg) so `support.catch_unraisable_exception` observes it."""
    hook = getattr(_sys, "unraisablehook", None)
    if hook is None:
        return
    args = _types.SimpleNamespace(
        exc_type=type(exc),
        exc_value=exc,
        exc_traceback=exc.__traceback__,
        err_msg=None,
        object=obj,
    )
    try:
        hook(args)
    except Exception:
        pass


_describe = _weave_lsprof.describe


class _CallEntry:
    """Aggregated stats for one code object / builtin (CPython's
    ``ProfilerEntry``)."""

    __slots__ = (
        "code",
        "callcount",
        "recursionLevel",
        "reccallcount",
        "tt",
        "it",
        "calls",
    )

    def __init__(self, code):
        self.code = code
        self.callcount = 0
        self.recursionLevel = 0
        self.reccallcount = 0
        self.tt = 0.0
        self.it = 0.0
        self.calls = {}


class _SubEntry:
    __slots__ = ("entry", "callcount", "recursionLevel", "reccallcount", "tt", "it")

    def __init__(self, entry):
        self.entry = entry
        self.callcount = 0
        self.recursionLevel = 0
        self.reccallcount = 0
        self.tt = 0.0
        self.it = 0.0


class _Context:
    """One live stack slot (CPython's ``ProfilerContext``)."""

    __slots__ = ("entry", "subentry", "previous", "t0", "subt")

    def __init__(self, entry, subentry, previous, now):
        self.entry = entry
        self.subentry = subentry
        self.previous = previous
        self.t0 = now
        # Time spent in sub-calls while this context was on top;
        # subtracted from the elapsed span to get inline time.
        self.subt = 0.0


class Profiler:
    """Profiler(timer=None, timeunit=None, subcalls=True, builtins=True)

    Builds a profiler object using the specified timer function.
    """

    def __init__(self, timer=None, timeunit=0.0, subcalls=True, builtins=True):
        self._timer = timer
        self._timeunit = float(timeunit or 0.0)
        self._subcalls = bool(subcalls)
        self._builtins = bool(builtins)
        self._entries = {}
        self._current = None
        self._enabled = False
        self._core = _weave_lsprof.new() if timer is None else None

    # -- timing ------------------------------------------------------

    def _now(self):
        # CPython `CallExternalTimer`: with a timeunit the result is
        # read as an integer (PyLong_AsLongLong), otherwise as a double
        # (PyFloat_AsDouble); a conversion failure (bpo-3895: a timer
        # returning a type) is swallowed into the unraisable hook and
        # timed as 0.0 rather than crashing during dealloc/disable.
        result = self._timer()
        try:
            if self._timeunit > 0.0:
                return _operator.index(result)
            return float(result)
        except BaseException as exc:
            _report_unraisable(exc, self)
            return 0.0

    def _scale(self, delta):
        if self._timeunit:
            return delta * self._timeunit
        # External timers returning float seconds scale by 1; integer
        # timers without a unit report raw counts like CPython.
        return delta

    # -- lifecycle ---------------------------------------------------

    def enable(self, subcalls=True, builtins=True):
        mon = _sys.monitoring
        tool = mon.PROFILER_ID
        mon.use_tool_id(tool, "cProfile")
        self._subcalls = bool(subcalls)
        self._builtins = bool(builtins)
        E = mon.events
        events = 0
        for event, name in (
            (E.PY_START, "_pystart_callback"),
            (E.PY_RESUME, "_pystart_callback"),
            (E.PY_THROW, "_pythrow_callback"),
            (E.PY_RETURN, "_pyreturn_callback"),
            (E.PY_YIELD, "_pyreturn_callback"),
            (E.PY_UNWIND, "_pyreturn_callback"),
            (E.CALL, "_ccall_callback"),
            (E.C_RETURN, "_creturn_callback"),
            (E.C_RAISE, "_creturn_callback"),
        ):
            mon.register_callback(tool, event, getattr(self, name))
            events |= event
        self._enabled = True
        if self._core is not None:
            self._core(0, self._subcalls, self._builtins)
        mon.set_events(tool, events)

    def disable(self):
        if not self._enabled:
            return
        if self._core is not None:
            self._core(1)
        _sys.monitoring.free_tool_id(_sys.monitoring.PROFILER_ID)
        self._enabled = False
        if self._core is not None:
            return
        # (CPython's profiler sees its own `disable` called.)
        if self._builtins:
            self._push("<method 'disable' of '_lsprof.Profiler' objects>",
                       self._now())
        # Close every context still on the stack so partially-profiled
        # frames report their time-so-far (CPython flushes on disable
        # via `flush_unmatched`).
        now = self._now()
        while self._current is not None:
            self._pop_context(now)

    def clear(self):
        if self._core is not None:
            self._core(3)
        self._entries = {}
        self._current = None

    # -- event plumbing ----------------------------------------------

    def _get_entry(self, code):
        entry = self._entries.get(code)
        if entry is None:
            entry = _CallEntry(code)
            self._entries[code] = entry
        return entry

    def _enter(self, code):
        now = self._now()
        if not self._enabled:
            # gh-120289 (`initContext` in _lsprof.c): the external timer
            # disabled the profiler mid-call — report and bail instead
            # of pushing a context onto a dead profiler.
            _report_unraisable(
                RuntimeError("the profiler was disabled during the timer call"),
                self,
            )
            return
        self._push(code, now)

    def _push(self, code, now):
        entry = self._get_entry(code)
        entry.callcount += 1
        if entry.recursionLevel:
            entry.reccallcount += 1
        entry.recursionLevel += 1
        subentry = None
        if self._subcalls and self._current is not None:
            caller = self._current.entry
            subentry = caller.calls.get(code)
            if subentry is None:
                subentry = _SubEntry(entry)
                caller.calls[code] = subentry
            subentry.callcount += 1
            if subentry.recursionLevel:
                subentry.reccallcount += 1
            subentry.recursionLevel += 1
        self._current = _Context(entry, subentry, self._current, now)

    def _pop(self, code):
        ctx = self._current
        if ctx is None:
            return
        # Unmatched return (profiler enabled mid-call-stack): ignore
        # returns whose code doesn't match the top context.
        if ctx.entry.code != code:
            return
        now = self._now()
        if not self._enabled:
            # gh-120289 (`Stop` in _lsprof.c): the external timer
            # disabled the profiler mid-return; `disable()` already
            # flushed the context stack.
            _report_unraisable(
                RuntimeError("the profiler was disabled during the timer call"),
                self,
            )
            return
        self._pop_context(now)

    def _pop_context(self, now):
        ctx = self._current
        tt = self._scale(now - ctx.t0)
        it = tt - self._scale(ctx.subt)
        if it < 0:
            it = 0.0
        entry = ctx.entry
        entry.recursionLevel -= 1
        if entry.recursionLevel == 0:
            entry.tt += tt
        entry.it += it
        sub = ctx.subentry
        if sub is not None:
            sub.recursionLevel -= 1
            if sub.recursionLevel == 0:
                sub.tt += tt
            sub.it += it
        parent = ctx.previous
        if parent is not None:
            parent.subt += now - ctx.t0
        self._current = parent

    # The `sys.monitoring` callbacks (CPython's are methods too:
    # `test_cprofile.test_crash_with_not_enough_args` probes their arity).
    def _pystart_callback(self, code, instruction_offset):
        self._enter(code)

    def _pythrow_callback(self, code, instruction_offset, exception):
        self._enter(code)

    def _pyreturn_callback(self, code, instruction_offset, retval):
        self._pop(code)

    def _ccall_callback(self, code, instruction_offset, callable, self_arg):
        if self._builtins:
            name = _describe(callable, self_arg)
            if name is not None:
                self._enter(name)

    def _creturn_callback(self, code, instruction_offset, callable, self_arg):
        if self._builtins:
            name = _describe(callable, self_arg)
            if name is not None:
                self._pop(name)

    # -- reporting ----------------------------------------------------

    def getstats(self):
        """getstats() -> list of profiler_entry objects"""
        if self._core is not None:
            return [
                profiler_entry(
                    code, count, rec, tt, it,
                    calls and [profiler_subentry(*sub) for sub in calls],
                )
                for code, count, rec, tt, it, calls in self._core(2)
            ]
        out = []
        for entry in self._entries.values():
            calls = []
            for sub in entry.calls.values():
                calls.append(
                    profiler_subentry(
                        sub.entry.code,
                        sub.callcount,
                        sub.reccallcount,
                        sub.tt,
                        sub.it,
                    )
                )
            out.append(
                profiler_entry(
                    entry.code,
                    entry.callcount,
                    entry.reccallcount,
                    entry.tt,
                    entry.it,
                    calls or None,
                )
            )
        return out
