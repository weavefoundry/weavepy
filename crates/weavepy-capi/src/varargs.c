/*
 * varargs.c — variadic helpers for the WeavePy C-API.
 *
 * These functions exist in C because Rust on stable does not
 * support receiving `va_list` arguments. The implementations are
 * deliberately tiny: they walk the format string, peel off each
 * unit, and dispatch to a non-variadic Rust helper that does the
 * actual conversion.
 *
 * PyArg_ParseTuple / PyArg_ParseTupleAndKeywords take every unit that CPython
 * documents, and word their errors as it does. The most used:
 *
 *     i      → int*
 *     I      → unsigned int*
 *     l      → long*
 *     L      → long long*
 *     n      → Py_ssize_t*
 *     f      → float*
 *     d      → double*
 *     s      → const char**
 *     s#     → const char**, Py_ssize_t*
 *     y      → const char**           (bytes)
 *     y#     → const char**, Py_ssize_t*
 *     O      → PyObject **            (any object, no type check)
 *     O!     → PyTypeObject*, PyObject**  (with type check)
 *     p      → int*                   (boolean)
 *
 *   Format-string control characters:
 *     |      separator: subsequent units are optional
 *     :name  the function's name, for its errors
 *     ;text  the message of its errors
 *
 *   Py_BuildValue:
 *     i / I / l / L / n   → int family
 *     f / d              → float family
 *     s                  → const char* (str)
 *     s#                 → const char*, Py_ssize_t (str)
 *     y / y#             → bytes
 *     O                  → PyObject*  (steals ref unless 'N' is used)
 *     N                  → PyObject*  (steals ref)
 *     (...)              → tuple
 *     [...]              → list
 *     {...}              → dict (alternating key, value pairs)
 *     z / z#             → str-or-None (None if pointer is NULL)
 *
 *   An unknown unit of Py_BuildValue's is a SystemError, as in CPython.
 */

#include "../include/Python.h"

#include <ctype.h>
#include <limits.h>
#include <signal.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* --------------------------------------------------------------
 * Debug crash handler (RFC 0046, wave 4).
 *
 * Dumping a native backtrace on SIGSEGV/SIGBUS/SIGABRT is invaluable
 * when a freshly-loaded C extension (e.g. numpy's `_multiarray_umath`
 * `Py_mod_exec`) faults deep inside its own initialiser, where lldb is
 * unavailable. The handler uses async-signal-safe `backtrace*` and then
 * re-raises with the default disposition so the real exit status is
 * preserved. Installed only when `WEAVEPY_CRASH_BT` is set.
 *
 * `execinfo.h`/`backtrace*`, `<unistd.h>`, and signals such as `SIGBUS`
 * are POSIX-only, so on Windows the installer is a no-op that still
 * resolves the `extern` symbol referenced from `interp.rs`.
 * -------------------------------------------------------------- */

#if !defined(_WIN32)

#include <execinfo.h>
#include <unistd.h>
#include <sys/ucontext.h>

/* Async-signal-safe hex writer for the fault diagnostic below. */
static void weavepy_write_hex(const char *label, unsigned long long v) {
    char buf[32];
    int i = 0;
    buf[i++] = ' ';
    static const char hex[] = "0123456789abcdef";
    buf[i++] = '0';
    buf[i++] = 'x';
    for (int shift = 60; shift >= 0; shift -= 4) {
        buf[i++] = hex[(v >> shift) & 0xf];
    }
    buf[i++] = '\n';
    write(2, label, strlen(label));
    write(2, buf, i);
}

static void weavepy_crash_handler_si(int sig, siginfo_t *info, void *ucv) {
    const char *msg = "\n[weavepy] FAULTV2 caught fatal signal; native backtrace:\n";
    write(2, msg, strlen(msg));
    weavepy_write_hex("[weavepy] fault addr:",
                      (unsigned long long)(uintptr_t)(info ? info->si_addr : (void *)0));
    void *frames[512];
    int n = 0;
#if defined(__APPLE__) && defined(__aarch64__)
    if (ucv) {
        ucontext_t *uc = (ucontext_t *)ucv;
        if (uc->uc_mcontext) {
            unsigned long long pc = (unsigned long long)uc->uc_mcontext->__ss.__pc;
            unsigned long long lr = (unsigned long long)uc->uc_mcontext->__ss.__lr;
            unsigned long long fp = (unsigned long long)uc->uc_mcontext->__ss.__fp;
            weavepy_write_hex("[weavepy] pc:", pc);
            weavepy_write_hex("[weavepy] lr:", lr);
            /* Manually walk the arm64 frame-pointer chain from the
             * interrupted context. backtrace() from a signal handler on
             * macOS only sees the handler's own (alt-stack) frames, so to
             * capture the *faulting* stack (e.g. a recursion cycle that
             * overflowed) we chase [fp] = {saved_fp, saved_lr}. */
            frames[n++] = (void *)pc;
            if (lr) frames[n++] = (void *)lr;
            unsigned long long cur = fp;
            unsigned long long prev = 0;
            while (cur && cur > prev && n < 500) {
                unsigned long long next = *(unsigned long long *)cur;
                unsigned long long ret = *(unsigned long long *)(cur + 8);
                if (!ret) break;
                frames[n++] = (void *)ret;
                prev = cur;
                cur = next;
            }
        }
    }
#endif
    if (n == 0) {
        n = backtrace(frames, 512);
    }
    backtrace_symbols_fd(frames, n, 2);
    signal(sig, SIG_DFL);
    raise(sig);
}

/* Alternate signal stack so the handler can run even when the main
 * stack is exhausted (the recursion-driven stack-overflow case). */
static char weavepy_altstack[SIGSTKSZ > 65536 ? SIGSTKSZ : 65536];

void weavepy_install_crash_handler(void) {
    stack_t ss;
    memset(&ss, 0, sizeof(ss));
    ss.ss_sp = weavepy_altstack;
    ss.ss_size = sizeof(weavepy_altstack);
    ss.ss_flags = 0;
    sigaltstack(&ss, NULL);

    struct sigaction sa;
    memset(&sa, 0, sizeof(sa));
    sa.sa_sigaction = weavepy_crash_handler_si;
    sa.sa_flags = SA_SIGINFO | SA_ONSTACK;
    sigemptyset(&sa.sa_mask);
    sigaction(SIGSEGV, &sa, NULL);
    sigaction(SIGBUS, &sa, NULL);
    sigaction(SIGABRT, &sa, NULL);
    sigaction(SIGILL, &sa, NULL);
}

#else /* _WIN32 */

void weavepy_install_crash_handler(void) {}

#endif /* _WIN32 */

/* --------------------------------------------------------------
 * Forward declarations of Rust helpers (matching argparse.rs).
 * -------------------------------------------------------------- */

extern int _WeavePy_Arg_Length(PyObject *args);
extern PyObject *_WeavePy_Arg_Item(PyObject *args, int i);
extern long long _WeavePy_Arg_LongLong(PyObject *arg);
extern Py_ssize_t _WeavePy_Arg_Ssize(PyObject *arg);
extern int _WeavePy_Arg_Complex(PyObject *arg, double *dest);
extern int _WeavePy_Arg_ReleasesBuffer(PyObject *arg);
extern const char *_WeavePy_Arg_TypeName(PyObject *arg);
extern const char *_WeavePy_Type_CName(PyTypeObject *type);

/* Not in the local single-header Python.h. */
#ifndef Py_CLEANUP_SUPPORTED
#define Py_CLEANUP_SUPPORTED 0x20000
#endif
extern int PyIndex_Check(PyObject *o);
extern unsigned long long PyLong_AsUnsignedLongLongMask(PyObject *o);
extern uint32_t PyUnicode_ReadChar(PyObject *o, Py_ssize_t i);
extern int PyErr_WarnFormat(PyObject *category, Py_ssize_t level, const char *fmt, ...);
extern PyObject *_WeavePy_Kwargs_Pop(PyObject *kwargs, const char *key);
extern int _WeavePy_Kwargs_Len(PyObject *kwargs);
extern int _WeavePy_Kwargs_Match(PyObject *kwargs, char **kwlist, int n, PyObject **found);
extern PyObject *const *_WeavePy_Arg_Slots(PyObject *args);
extern const char *_WeavePy_Kwargs_KeyAt(PyObject *kwargs, int i);
extern void _WeavePy_Arg_Tether(PyObject *owner, PyObject *arg);

/* Defined in wave4.rs / strings.rs; the local single-header Python.h
 * doesn't declare these. */
extern PyObject *PySys_GetObject(const char *name);
extern PyObject *PyUnicode_DecodeUTF8(const char *s, Py_ssize_t size,
                                      const char *errors);
extern PyTypeObject PyType_Type;

extern PyObject *_WeavePy_Build_None(void);
extern PyObject *_WeavePy_Build_FromI64(long long v);
extern PyObject *_WeavePy_Build_FromU64(unsigned long long v);
extern PyObject *_WeavePy_Build_FromDouble(double v);
extern PyObject *_WeavePy_Build_FromString(const char *s);
extern PyObject *_WeavePy_Build_FromStringAndSize(const char *s, Py_ssize_t n);
extern PyObject *_WeavePy_Build_FromBytesAndSize(const char *s, Py_ssize_t n);
extern PyObject *_WeavePy_Build_TupleFromArray(Py_ssize_t n, PyObject **items);
extern PyObject *_WeavePy_Build_ListFromArray(Py_ssize_t n, PyObject **items);
extern PyObject *_WeavePy_Build_DictFromArrays(Py_ssize_t n, PyObject **keys, PyObject **values);
extern void _WeavePy_Format_Set(PyObject *ty, const char *msg, Py_ssize_t len);
extern PyObject *_WeavePy_TuplePackFromArray(Py_ssize_t n, PyObject **items);

/* --------------------------------------------------------------
 * Format-string parser shared between PyArg_ParseTuple and
 * PyArg_ParseTupleAndKeywords.
 * -------------------------------------------------------------- */

/* What was made for the caller, and goes again if a later argument is of no
 * use: a `Py_buffer` (no `free` and no `again`), the text of an `es`, or what
 * an `O&`'s function said that it cleans up. */
typedef int (*converter_fn)(PyObject *, void *);
typedef struct {
    void *at;
    converter_fn again;
    bool text;
} made;

#define MOST_MADE 24
#define MOST_LEVELS 16

typedef struct {
    const char *fmt;          /* pointer into the format string */
    bool optional;            /* set once we've crossed `|` */
    int n_made;
    int n_levels;             /* items within items, the innermost first */
    int levels[MOST_LEVELS];
    made made[MOST_MADE];
    /* What an argument had to be, and isn't, if there is no exception. */
    char msg[256];
} fmt_state;

static void fmt_init(fmt_state *st, const char *fmt) {
    st->fmt = fmt;
    st->optional = false;
    st->n_made = 0;
    st->n_levels = 0;
    st->msg[0] = '\0';
}

static void fmt_made(fmt_state *st, void *at, converter_fn again, bool text) {
    if (st->n_made < MOST_MADE) {
        made m = {at, again, text};
        st->made[st->n_made++] = m;
    }
}

/* `arg` isn't what the unit takes: `must` says what is. (In parentheses, a
 * message of its own.) */
static int not_a(fmt_state *st, const char *must, PyObject *arg) {
    if (must[0] == '(') {
        snprintf(st->msg, sizeof(st->msg), "%.100s", must);
    } else {
        snprintf(st->msg, sizeof(st->msg), "must be %.50s, not %.50s", must,
                 _WeavePy_Arg_TypeName(arg));
    }
    return -1;
}

/* Argument `at` (none, if 0) couldn't be converted: the error, and what was
 * made for the arguments before it goes. Always 0. */
static int parse_failed(fmt_state *st, int at, const char *fname, const char *message) {
    if (!PyErr_Occurred()) {
        char buf[700];
        if (!message) {
            size_t n = 0;
            if (fname) n += snprintf(buf, sizeof(buf), "%.200s() ", fname);
            n += snprintf(buf + n, sizeof(buf) - n, "argument");
            if (at != 0) n += snprintf(buf + n, sizeof(buf) - n, " %d", at);
            for (int i = st->n_levels; i-- > 0 && n < 220;) {
                n += snprintf(buf + n, sizeof(buf) - n, ", item %d", st->levels[i]);
            }
            snprintf(buf + n, sizeof(buf) - n, " %.256s", st->msg);
            message = buf;
        }
        PyErr_SetString(st->msg[0] == '(' ? PyExc_SystemError : PyExc_TypeError, message);
    }
    while (st->n_made > 0) {
        made *m = &st->made[--st->n_made];
        if (m->again) {
            m->again(NULL, m->at);
        } else if (m->text) {
            PyMem_Free(*(char **)m->at);
            *(char **)m->at = NULL;
        } else {
            PyBuffer_Release((Py_buffer *)m->at);
        }
    }
    return 0;
}

/* The name of the function in `fmt` (`:name`), or its message (`;text`). */
static void fmt_names(const char *fmt, const char **fname, const char **message) {
    const char *p = strpbrk(fmt, ":;");
    *fname = p && *p == ':' ? p + 1 : NULL;
    *message = p && *p == ';' ? p + 1 : NULL;
}

/* Pull one argument from the args tuple at `index`, returning a
 * borrowed reference (caller must Py_DECREF when done). */
static PyObject *fetch_arg(PyObject *args, int index) {
    return _WeavePy_Arg_Item(args, index);
}

/* Nested-sequence group support (CPython `converttuple`). Forward-
 * declared here because `parse_one` and `parse_group` are mutually
 * recursive (a group element may itself be a group). */
static int parse_group(fmt_state *st, PyObject *arg, va_list *ap);
static int count_group_units(const char *p);

/* The `s*`/`z*`/`y*`/`w*` units fill a caller-owned `Py_buffer` through
 * the buffer protocol (CPython's `getbuffer`). `s*`/`z*` additionally accept
 * a str (a read-only view over its UTF-8 bytes), `z*` maps None to a NULL
 * buffer, and `w*` demands a writable exporter. The caller releases the view
 * with `PyBuffer_Release`, exactly the CPython contract. */
static int parse_star_buffer(fmt_state *st, char unit, PyObject *arg, va_list *ap) {
    Py_buffer *view = va_arg(*ap, Py_buffer *);
    int rc;
    if (unit == 'z' && arg == Py_None) {
        rc = PyBuffer_FillInfo(view, NULL, NULL, 0, 1, PyBUF_SIMPLE);
    } else if (unit == 'w') {
        if (PyObject_GetBuffer(arg, view, PyBUF_WRITABLE) != 0) {
            PyErr_Clear();
            return not_a(st, "read-write bytes-like object", arg);
        }
        rc = 0;
    } else if (unit != 'y' && PyUnicode_Check(arg)) {
        Py_ssize_t len = 0;
        const char *p = PyUnicode_AsUTF8AndSize(arg, &len);
        if (p == NULL) return not_a(st, "(unicode conversion error)", arg);
        rc = PyBuffer_FillInfo(view, arg, (void *)p, len, 1, PyBUF_SIMPLE);
    } else {
        rc = PyObject_GetBuffer(arg, view, PyBUF_SIMPLE);
        if (rc != 0) return not_a(st, "bytes-like object", arg);
    }
    if (rc != 0) return -1;
    if (unit == 'w' && !PyBuffer_IsContiguous(view, 'C')) {
        PyBuffer_Release(view);
        return not_a(st, "contiguous buffer", arg);
    }
    fmt_made(st, view, NULL, false);
    return 0;
}

/* The bytes of `arg`, which stay as long as it does. */
static int read_only_bytes(fmt_state *st, PyObject *arg, const char **p, Py_ssize_t *len) {
    if (PyBytes_Check(arg)) {
        return PyBytes_AsStringAndSize(arg, (char **)p, len);
    }
    if (_WeavePy_Arg_ReleasesBuffer(arg)) {
        return not_a(st, "read-only bytes-like object", arg);
    }
    Py_buffer view;
    if (PyObject_GetBuffer(arg, &view, PyBUF_SIMPLE) != 0) {
        return not_a(st, "bytes-like object", arg);
    }
    *p = (const char *)view.buf;
    *len = view.len;
    PyBuffer_Release(&view);
    return 0;
}

/* `es`, `et`, and those with `#`: a copy of the text in the encoding that the
 * caller names, in memory that the caller frees, or in its own with `#` and a
 * buffer that isn't NULL. */
static int parse_encoded(fmt_state *st, PyObject *arg, va_list *ap) {
    char sub = st->fmt[1];
    if (sub != 's' && sub != 't') {
        return not_a(st, "(unknown parser marker combination)", arg);
    }
    bool with_len = st->fmt[2] == '#';
    const char *encoding = va_arg(*ap, const char *);
    char **buffer = va_arg(*ap, char **);
    Py_ssize_t *plen = with_len ? va_arg(*ap, Py_ssize_t *) : NULL;
    if (buffer == NULL) return not_a(st, "(buffer is NULL)", arg);
    if (with_len && plen == NULL) return not_a(st, "(buffer_len is NULL)", arg);

    const char *src = NULL;
    Py_ssize_t len = 0;
    PyObject *encoded = NULL;
    if (sub == 't' && PyBytes_Check(arg)) {
        if (PyBytes_AsStringAndSize(arg, (char **)&src, &len) != 0) return -1;
    } else if (sub == 't' && PyByteArray_Check(arg)) {
        src = PyByteArray_AsString(arg);
        len = PyByteArray_Size(arg);
        if (src == NULL) return -1;
    } else if (PyUnicode_Check(arg)) {
        encoded = PyUnicode_AsEncodedString(arg, encoding ? encoding : "utf-8", NULL);
        if (!encoded) return not_a(st, "(encoding failed)", arg);
        if (!PyBytes_Check(encoded)) {
            Py_DECREF(encoded);
            return not_a(st, "(encoder failed to return bytes)", arg);
        }
        if (PyBytes_AsStringAndSize(encoded, (char **)&src, &len) != 0) {
            Py_DECREF(encoded);
            return -1;
        }
    } else {
        return not_a(st, sub == 't' ? "str, bytes or bytearray" : "str", arg);
    }

    /* With no length to give, a NUL in the text would cut it short. */
    if (!with_len && strlen(src) != (size_t)len) {
        Py_XDECREF(encoded);
        return not_a(st, "encoded string without null bytes", arg);
    }
    char *out = with_len ? *buffer : NULL;
    if (out && len + 1 > *plen) {
        PyErr_Format(PyExc_ValueError, "encoded string too long (%zd, maximum length %zd)",
                     len, *plen - 1);
        Py_XDECREF(encoded);
        return -1;
    }
    if (!out) {
        out = (char *)PyMem_Malloc((size_t)len + 1);
        if (!out) {
            Py_XDECREF(encoded);
            PyErr_NoMemory();
            return -1;
        }
        *buffer = out;
        fmt_made(st, buffer, NULL, true);
    }
    memcpy(out, src, (size_t)len);
    out[len] = '\0';
    if (plen) *plen = len;
    Py_XDECREF(encoded);
    st->fmt += with_len ? 3 : 2;
    return 0;
}

/* A signed integer from `least` to `most`; what it is called is `kind`. */
static int ranged(PyObject *arg, long long least, long long most, const char *kind,
                  long long *out) {
    long long v = _WeavePy_Arg_LongLong(arg);
    if (v == -1 && PyErr_Occurred()) return -1;
    if (v < least || v > most) {
        PyErr_Format(PyExc_OverflowError, "%s is %s", kind,
                     v < least ? "less than minimum" : "greater than maximum");
        return -1;
    }
    *out = v;
    return 0;
}

/* Convert a single format unit into the va_arg destination(s), as CPython's
 * `convertsimple`. Returns 0 on success, and -1 on failure, with an exception
 * set or `st->msg` saying what the argument had to be. */
static int parse_one(fmt_state *st, PyObject *arg, va_list *ap) {
    char unit = *st->fmt;
    char modifier = st->fmt[1];
    long long v;

    switch (unit) {
        case 0:
            return -1;
        /* A `(...)` group binds to *one* argument that must itself be a
         * sequence; its units are unpacked against that sequence's items
         * (CPython `converttuple`): numpy's `array_setstate` parses its
         * pickle state with `"(iO!O!iO):__setstate__"`. */
        case '(':
            return parse_group(st, arg, ap);
        case 'b': {
            unsigned char *dest = va_arg(*ap, unsigned char *);
            if (ranged(arg, 0, UCHAR_MAX, "unsigned byte integer", &v) != 0) return -1;
            *dest = (unsigned char)v;
            break;
        }
        case 'h': {
            short *dest = va_arg(*ap, short *);
            if (ranged(arg, SHRT_MIN, SHRT_MAX, "signed short integer", &v) != 0) return -1;
            *dest = (short)v;
            break;
        }
        case 'i': {
            int *dest = va_arg(*ap, int *);
            if (ranged(arg, INT_MIN, INT_MAX, "signed integer", &v) != 0) return -1;
            *dest = (int)v;
            break;
        }
        /* These wrap. */
        case 'B': case 'H': case 'I': {
            unsigned long long bits;
            void *dest = va_arg(*ap, void *);
            bits = PyLong_AsUnsignedLongLongMask(arg);
            if (bits == (unsigned long long)-1 && PyErr_Occurred()) return -1;
            if (unit == 'B') *(unsigned char *)dest = (unsigned char)bits;
            else if (unit == 'H') *(unsigned short *)dest = (unsigned short)bits;
            else *(unsigned int *)dest = (unsigned int)bits;
            break;
        }
        case 'k': {
            unsigned long *dest = va_arg(*ap, unsigned long *);
            if (!PyIndex_Check(arg)) return not_a(st, "int", arg);
            unsigned long long bits = PyLong_AsUnsignedLongLongMask(arg);
            if (bits == (unsigned long long)-1 && PyErr_Occurred()) return -1;
            *dest = (unsigned long)bits;
            break;
        }
        case 'K': case 'Q': {
            unsigned long long *dest = va_arg(*ap, unsigned long long *);
            if (!PyIndex_Check(arg)) return not_a(st, "int", arg);
            unsigned long long bits = PyLong_AsUnsignedLongLongMask(arg);
            if (bits == (unsigned long long)-1 && PyErr_Occurred()) return -1;
            *dest = bits;
            break;
        }
        case 'l': {
            long *dest = va_arg(*ap, long *);
            v = _WeavePy_Arg_LongLong(arg);
            if (v == -1 && PyErr_Occurred()) return -1;
            if (v < LONG_MIN || v > LONG_MAX) {
                PyErr_SetString(PyExc_OverflowError, "Python int too large to convert to C long");
                return -1;
            }
            *dest = (long)v;
            break;
        }
        case 'L': case 'q': {
            long long *dest = va_arg(*ap, long long *);
            v = PyLong_AsLongLong(arg);
            if (v == -1 && PyErr_Occurred()) return -1;
            *dest = v;
            break;
        }
        case 'n': {
            Py_ssize_t *dest = va_arg(*ap, Py_ssize_t *);
            Py_ssize_t n = _WeavePy_Arg_Ssize(arg);
            if (n == -1 && PyErr_Occurred()) return -1;
            *dest = n;
            break;
        }
        case 'f': {
            float *dest = va_arg(*ap, float *);
            double d = PyFloat_AsDouble(arg);
            if (d == -1.0 && PyErr_Occurred()) return -1;
            *dest = (float)d;
            break;
        }
        case 'd': {
            double *dest = va_arg(*ap, double *);
            double d = PyFloat_AsDouble(arg);
            if (d == -1.0 && PyErr_Occurred()) return -1;
            *dest = d;
            break;
        }
        case 'D': {
            double *dest = va_arg(*ap, double *);
            if (_WeavePy_Arg_Complex(arg, dest) != 0) return -1;
            break;
        }
        case 'c': {
            char *dest = va_arg(*ap, char *);
            const char *p;
            Py_ssize_t len;
            const char *kind;
            if (PyBytes_Check(arg)) {
                if (PyBytes_AsStringAndSize(arg, (char **)&p, &len) != 0) return -1;
                kind = "bytes";
            } else if (PyByteArray_Check(arg)) {
                p = PyByteArray_AsString(arg);
                len = PyByteArray_Size(arg);
                kind = "bytearray";
            } else {
                return not_a(st, "a byte string of length 1", arg);
            }
            if (len != 1) {
                snprintf(st->msg, sizeof(st->msg),
                         "must be a byte string of length 1, not a %s object of length %lld",
                         kind, (long long)len);
                return -1;
            }
            *dest = p[0];
            break;
        }
        case 'C': {
            int *dest = va_arg(*ap, int *);
            if (!PyUnicode_Check(arg)) return not_a(st, "a unicode character", arg);
            Py_ssize_t len = PyUnicode_GetLength(arg);
            if (len != 1) {
                snprintf(st->msg, sizeof(st->msg),
                         "must be a unicode character, not a string of length %lld",
                         (long long)len);
                return -1;
            }
            *dest = (int)PyUnicode_ReadChar(arg, 0);
            break;
        }
        case 'p': {
            int *dest = va_arg(*ap, int *);
            int truth = PyObject_IsTrue(arg);
            if (truth < 0) return -1;
            *dest = truth;
            break;
        }
        case 's': case 'z': case 'y': {
            if (modifier == '*') {
                if (parse_star_buffer(st, unit, arg, ap) != 0) return -1;
                st->fmt += 2;
                return 0;
            }
            const char **dest = va_arg(*ap, const char **);
            const char *p = NULL;
            Py_ssize_t len = 0;
            if (unit == 'z' && arg == Py_None) {
                /* A NULL. */
            } else if (unit != 'y' && PyUnicode_Check(arg)) {
                p = PyUnicode_AsUTF8AndSize(arg, &len);
                if (p == NULL) return not_a(st, "(unicode conversion error)", arg);
            } else if (unit == 'y' || modifier == '#') {
                if (read_only_bytes(st, arg, &p, &len) != 0) return -1;
            } else {
                return not_a(st, unit == 'z' ? "str or None" : "str", arg);
            }
            if (modifier == '#') {
                Py_ssize_t *plen = va_arg(*ap, Py_ssize_t *);
                *dest = p;
                *plen = len;
                st->fmt += 2;
                return 0;
            }
            if (p && strlen(p) != (size_t)len) {
                PyErr_SetString(PyExc_ValueError, unit == 'y' ? "embedded null byte"
                                                              : "embedded null character");
                return -1;
            }
            *dest = p;
            break;
        }
        case 'w':
            if (modifier != '*') {
                (void)va_arg(*ap, void *);
                return not_a(st, "(invalid use of 'w' format character)", arg);
            }
            if (parse_star_buffer(st, unit, arg, ap) != 0) return -1;
            st->fmt += 2;
            return 0;
        case 'e':
            return parse_encoded(st, arg, ap);
        case 'O': {
            if (modifier == '!') {
                /* A mismatched argument mustn't reach the caller, which takes
                 * what it's given for its own struct. */
                PyTypeObject *type = va_arg(*ap, PyTypeObject *);
                PyObject **dest = va_arg(*ap, PyObject **);
                if (type != NULL && !PyObject_TypeCheck(arg, type)) {
                    return not_a(st, _WeavePy_Type_CName(type), arg);
                }
                *dest = arg;
                st->fmt += 2;
                return 0;
            }
            if (modifier == '&') {
                /* MSVC's `va_arg` cannot accept a parenthesised
                 * function-pointer type directly, hence the typedef. */
                converter_fn converter = va_arg(*ap, converter_fn);
                void *dest = va_arg(*ap, void *);
                int res = converter(arg, dest);
                if (res == 0) return not_a(st, "(unspecified)", arg);
                if (res == Py_CLEANUP_SUPPORTED) fmt_made(st, dest, converter, false);
                st->fmt += 2;
                return 0;
            }
            /* A borrowed reference. What keeps it is the tuple that the
             * argument came from (see `_WeavePy_Arg_Tether`). */
            *va_arg(*ap, PyObject **) = arg;
            break;
        }
        case 'U': case 'S': case 'Y': {
            PyObject **dest = va_arg(*ap, PyObject **);
            if (!(unit == 'U'   ? PyUnicode_Check(arg)
                  : unit == 'S' ? PyBytes_Check(arg)
                                : PyByteArray_Check(arg))) {
                return not_a(st, unit == 'U' ? "str" : unit == 'S' ? "bytes" : "bytearray", arg);
            }
            *dest = arg;
            break;
        }
        default:
            return not_a(st, "(impossible<bad format char>)", arg);
    }
    st->fmt++;
    return 0;
}

/* Count the top-level format units inside a `(...)` group. `p` points
 * just past the opening `(`; scanning stops at the matching `)` (or a
 * `:`/`;`/NUL terminator for a malformed format). Nested groups count
 * as a single unit; only alpha unit-letters (bar the exponent flag
 * `e`) and `(` groups consume a sequence element. Mirrors the counting
 * pass of CPython's `converttuple`. */
static int count_group_units(const char *p) {
    int level = 0;
    int n = 0;
    for (;; p++) {
        char c = *p;
        if (c == '\0' || c == ':' || c == ';') {
            break;
        }
        if (c == '(') {
            if (level == 0) n++;
            level++;
            continue;
        }
        if (c == ')') {
            if (level == 0) break;
            level--;
            continue;
        }
        if (level == 0 && isalpha((unsigned char)c) && c != 'e') {
            n++;
        }
    }
    return n;
}

/* Whether a unit of the group that `f` is in, or of one within it, gives
 * out what belongs to the item (a text's or a buffer's bytes, or the object
 * itself): of a sequence other than a tuple, nothing may keep that alive. */
static bool group_borrows(const char *f) {
    int level = 0;
    for (; *f && *f != ':' && *f != ';'; f++) {
        switch (*f) {
            case '(':
                level++;
                break;
            case ')':
                if (level-- == 0) return false;
                break;
            case 'e': /* (`es` and `et` give out a copy.) */
                if (f[1] == 's' || f[1] == 't') f++;
                break;
            case 's':
            case 'y':
            case 'z':
                if (f[1] != '*') return true;
                break;
            case 'O':
                if (f[1] != '&') return true;
                break;
            case 'S':
            case 'U':
            case 'Y':
                return true;
            default:
                break;
        }
    }
    return false;
}

/* Parse a `(...)` nested-sequence group. On entry `st->fmt` points at
 * the `(`. The bound argument must be a sequence whose length equals
 * the number of top-level units inside the group; each element is then
 * converted against the corresponding inner unit (recursing through
 * `parse_one`, so groups nest). Mirrors CPython's `converttuple`. */
static int parse_group(fmt_state *st, PyObject *arg, va_list *ap) {
    int n = count_group_units(st->fmt + 1);
    int len = _WeavePy_Arg_Length(arg);
    if (len < 0 && PySequence_Check(arg) && !PyBytes_Check(arg)) {
        len = (int)PySequence_Size(arg);
        if (len < 0) return -1;
    }
    if (len < 0 || PyUnicode_Check(arg)) {
        snprintf(st->msg, sizeof(st->msg), "must be %d-item tuple, not %.50s", n,
                 _WeavePy_Arg_TypeName(arg));
        return -1;
    }
    bool tuple = PyTuple_Check(arg);
    if (!tuple && group_borrows(st->fmt + 1) &&
        PyErr_WarnFormat(PyExc_DeprecationWarning, 0,
                         "argument must be %d-item tuple, not %.50s", n,
                         _WeavePy_Arg_TypeName(arg)) < 0) {
        return -1;
    }
    if (len != n) {
        snprintf(st->msg, sizeof(st->msg), "must be %s of length %d, not %d",
                 tuple ? "tuple" : "sequence", n, len);
        return -1;
    }
    st->fmt++; /* consume '(' */
    int i = 0;
    while (*st->fmt && *st->fmt != ')') {
        char c = *st->fmt;
        /* Whitespace / commas are cosmetic separators inside a group. */
        if (c == ' ' || c == '\t' || c == ',') {
            st->fmt++;
            continue;
        }
        PyObject *elem = fetch_arg(arg, i);
        if (!elem && !PyErr_Occurred()) elem = PySequence_GetItem(arg, i);
        if (!elem) {
            PyErr_Clear();
            snprintf(st->msg, sizeof(st->msg), "is not retrievable");
        }
        int rc = elem ? parse_one(st, elem, ap) : -1;
        if (rc != 0) {
            Py_XDECREF(elem);
            if (st->n_levels < MOST_LEVELS) st->levels[st->n_levels++] = i;
            return -1;
        }
        /* An inner `O` unit stored `elem` borrowed (CPython semantics);
         * transfer the fetch reference to the group sequence's lifetime
         * instead of dropping it, so the borrow stays valid until the
         * call's argument objects are released. */
        _WeavePy_Arg_Tether(arg, elem);
        i++;
    }
    if (*st->fmt == ')') st->fmt++;
    return 0;
}

/* Advance `st->fmt` over one format unit *and* consume the matching
 * number of `va_arg` destination pointers WITHOUT storing anything —
 * CPython's `skipitem()`. This must run for every optional slot the
 * caller did not supply, otherwise the `va_list` desynchronises and
 * every later unit writes through the wrong destination. (pandas'
 * `ujson_dumps` uses `O|OiOssOOi` and omits `encode_html_chars`; without
 * this the kw `date_unit='ms'` landed in the `orient` pointer, raising
 * "Invalid value 'ms' for option 'orient'".)
 *
 * Every PyArg parse destination is a pointer (the `#` length slots and
 * `O&`'s converter are all pointer-sized), so reading each skipped slot
 * as `void *` is ABI-correct on every supported target. The fmt-cursor
 * advancement mirrors `parse_one` exactly. */
static void skip_one(fmt_state *st, va_list *ap) {
    char unit = *st->fmt;
    if (unit == 0) return;
    char modifier = st->fmt[1];
    switch (unit) {
        case 'O':
            if (modifier == '!' || modifier == '&') {
                (void)va_arg(*ap, void *);
                (void)va_arg(*ap, void *);
                st->fmt += 2;
            } else {
                (void)va_arg(*ap, void *);
                st->fmt++;
            }
            return;
        case '(': {
            /* What its units would be given. */
            int level = 0;
            do {
                char c = *st->fmt;
                if (c == '(') level++;
                if (c == ')') level--;
                if (c != '(' && isalpha((unsigned char)c)) {
                    skip_one(st, ap);
                } else {
                    st->fmt++;
                }
            } while (level > 0 && *st->fmt);
            return;
        }
        case 's': case 'z': case 'y': case 'w':
            (void)va_arg(*ap, void *); /* buffer pointer */
            if (modifier == '#') {
                (void)va_arg(*ap, void *); /* length pointer */
                st->fmt += 2;
            } else if (modifier == '*') {
                st->fmt += 2;
            } else {
                st->fmt++;
            }
            return;
        case 'i': case 'I': case 'h': case 'H': case 'b': case 'B':
        case 'l': case 'k': case 'L': case 'q': case 'K': case 'Q':
        case 'n': case 'f': case 'd': case 'p': case 'U':
        case 'S': case 'Y': case 'c': case 'C': case 'D':
            (void)va_arg(*ap, void *);
            st->fmt++;
            return;
        case 'e':
            /* `es`/`et` (+`#`): encoding value + buffer dest (+ length). */
            (void)va_arg(*ap, void *);
            (void)va_arg(*ap, void *);
            if ((modifier == 's' || modifier == 't') && st->fmt[2] == '#') {
                (void)va_arg(*ap, void *);
                st->fmt += 3;
            } else {
                st->fmt += 2;
            }
            return;
        default:
            /* Unknown conversion code: consume one pointer to stay in sync
             * (see the matching note in `parse_one`). Only alpha codes carry
             * a va_arg; punctuation is handled by the callers. */
            if (isalpha((unsigned char)unit)) {
                (void)va_arg(*ap, void *);
            }
            st->fmt++;
            return;
    }
}

/* NB: `va_list` is an *array type* on the x86_64 SysV ABI
 * (`__va_list_tag[1]`). Passing it by value to a function makes the
 * parameter decay to `__va_list_tag *`, so `&ap` inside the callee
 * is `__va_list_tag **` — NOT the `__va_list_tag (*)[1]` that the
 * `va_list *` parameter of nested helpers expects. Reading a
 * variadic argument through that wrong pointer pulls random bytes
 * out of the stack and the caller then writes through a bogus
 * destination, which is exactly the SIGSEGV that was tripping the
 * `capi_loader` test on Linux CI.
 *
 * The fix is the CPython convention: take the va_list **by
 * pointer** all the way down so the pointer arithmetic stays
 * type-correct.
 */
static int parse_args_from(PyObject *args, const char *fmt, va_list *ap, bool compat) {
    fmt_state st;
    fmt_init(&st, fmt);
    /* First pass: count the units, and those before `|`. A `(...)` group is a
     * *single* argument (a nested sequence), so its inner unit-letters
     * aren't counted: numpy's `"(iO!O!iO)"` takes one, the state tuple. And
     * every alphabetic unit is one argument, except the `e` encoding prefix
     * (its trailing `s`/`t` is the counted unit). Modifiers like `#`, `!`,
     * `&`, `*` consume extra C varargs but no extra Python arguments. */
    int min = -1, max = 0, level = 0;
    const char *p = fmt;
    for (; *p && *p != ':' && *p != ';'; p++) {
        char c = *p;
        if (c == '(') {
            if (level++ == 0) max++;
        } else if (c == ')') {
            if (level > 0) level--;
        } else if (level > 0) {
            continue;
        } else if (c == '|') {
            min = max;
        } else if (isalpha((unsigned char)c) && c != 'e') {
            max++;
        }
    }
    const char *fname = *p == ':' ? p + 1 : NULL;
    const char *message = *p == ';' ? p + 1 : NULL;
    if (min < 0) min = max;

    if (compat) {
        /* `PyArg_Parse`: the one argument itself. */
        if (max == 0 && !args) return 1;
        if (max != 1 || min != 1) {
            PyErr_SetString(PyExc_SystemError, "old style getargs format uses new features");
            return 0;
        }
        if (!args) {
            PyErr_Format(PyExc_TypeError, "%.150s%s takes at least one argument",
                         fname ? fname : "function", fname ? "()" : "");
            return 0;
        }
        return parse_one(&st, args, ap) == 0 ? 1 : parse_failed(&st, 0, fname, message);
    }

    int n_args = _WeavePy_Arg_Length(args);
    if (n_args < 0) {
        PyErr_SetString(PyExc_SystemError,
                        "new style getargs format but argument is not a tuple");
        return 0;
    }
    if (n_args < min || n_args > max) {
        if (message) {
            PyErr_SetString(PyExc_TypeError, message);
        } else {
            int bound = n_args < min ? min : max;
            PyErr_Format(PyExc_TypeError, "%.150s%s takes %s %d argument%s (%d given)",
                         fname ? fname : "function", fname ? "()" : "",
                         min == max       ? "exactly"
                         : n_args < min ? "at least"
                                        : "at most",
                         bound, bound == 1 ? "" : "s", n_args);
        }
        return 0;
    }

    PyObject *const *slots = n_args > 0 ? _WeavePy_Arg_Slots(args) : NULL;
    for (int i = 0; i < n_args;) {
        char c = *st.fmt;
        if (c == '|' || c == ' ' || c == '\t') {
            st.fmt++;
            continue;
        }
        PyObject *arg = slots ? slots[i] : fetch_arg(args, i);
        if (!arg) {
            PyErr_SetString(PyExc_SystemError, "PyArg_ParseTuple: NULL arg");
            return parse_failed(&st, i + 1, fname, message);
        }
        if (parse_one(&st, arg, ap) != 0) {
            if (!slots) Py_DECREF(arg);
            return parse_failed(&st, i + 1, fname, message);
        }
        /* An `O`/`U` unit stored `arg` borrowed (CPython semantics);
         * transfer the fetch reference to the args tuple's lifetime so
         * the borrow stays valid until the bridge releases the tuple
         * after the C call returns — exactly CPython's contract. */
        if (!slots) _WeavePy_Arg_Tether(args, arg);
        i++;
    }
    return 1;
}

int PyArg_ParseTuple(PyObject *args, const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    int rc = parse_args_from(args, fmt, &ap, false);
    va_end(ap);
    return rc;
}

int PyArg_Parse(PyObject *args, const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    int rc = parse_args_from(args, fmt, &ap, true);
    va_end(ap);
    return rc;
}

int PyArg_VaParse(PyObject *args, const char *fmt, va_list ap) {
    /* Re-establish a *real* va_list local (not a decayed pointer)
     * so `&local` has the correct `va_list *` ABI shape. See the
     * note above `parse_args_from`. */
    va_list local;
    va_copy(local, ap);
    int rc = parse_args_from(args, fmt, &local, false);
    va_end(local);
    return rc;
}

/* --------------------------------------------------------------
 * Keyword-aware parse.
 *
 * `kwlist` is a NULL-terminated array of `char *` names — one per
 * format slot, in order. CPython lets the caller pass each
 * argument either positionally or by keyword. We mirror that:
 *
 *   1. Walk the format string and `kwlist` together.
 *   2. For each slot, prefer the positional arg if present;
 *      otherwise look the slot's name up in `kwargs`.
 *   3. After consuming all slots, if any kwargs are left over,
 *      raise TypeError("unexpected keyword").
 *
 * Format-string conventions: a leading `$` (CPython 3.8+) makes
 * subsequent units keyword-only. We honour it.
 * -------------------------------------------------------------- */
#define MATCHED 40

/* How many arguments `fmt` takes, and how many it needs at `least`. */
static void count_units(const char *fmt, int *least, int *all) {
    int level = 0;
    bool past = false;
    *least = *all = 0;
    for (const char *p = fmt; *p && *p != ':' && *p != ';'; p++) {
        char c = *p;
        if (c == '|' || c == '$') past = true;
        bool one = level == 0 && (c == '(' || (isalpha((unsigned char)c) && c != 'e'));
        if (c == '(') level++;
        if (c == ')') level--;
        *all += one;
        *least += one && !past;
    }
}

static int parse_args_kw_from(PyObject *args, PyObject *kwargs, const char *fmt,
                              char **kwlist, va_list *ap) {
    fmt_state st;
    fmt_init(&st, fmt);
    int n_args = _WeavePy_Arg_Length(args);
    int kw_remaining = _WeavePy_Kwargs_Len(kwargs);
    int positional_idx = 0;
    int slot_idx = 0;
    bool keyword_only = false;
    int n_consumed_kw = 0;
    int twice = -1;
    /* What `args` has, when it can be read in place: each item then lasts as
     * long as `args` does. And what `kwargs` has under each name, looked up
     * together, which `kwargs` keeps. */
    PyObject *const *slots = n_args > 0 ? _WeavePy_Arg_Slots(args) : NULL;
    PyObject *found[MATCHED];
    bool matched = false;
    const char *fname, *message;
    fmt_names(fmt, &fname, &message);
    const char *parens = fname ? "()" : "";
    /* How many come first that have no name. */
    int unnamed = 0;
    while (kwlist && kwlist[unnamed] && !*kwlist[unnamed]) unnamed++;

    if (kwlist) {
        int len = 0;
        while (kwlist[len]) len++;
        if (n_args + kw_remaining > len) {
            PyErr_Format(PyExc_TypeError,
                         "%.200s%s takes at most %d %sargument%s (%d given)",
                         fname ? fname : "function", parens, len,
                         n_args == 0 ? "keyword " : "", len == 1 ? "" : "s",
                         n_args + kw_remaining);
            return 0;
        }
    }

    if (kwlist && kw_remaining > 0) {
        int len = 0;
        while (len < MATCHED && kwlist[len]) len++;
        if (len < MATCHED) {
            matched = _WeavePy_Kwargs_Match(kwargs, kwlist, len, found) != 0;
        }
    }

    while (*st.fmt) {
        char c = *st.fmt;
        if (c == '|') { st.optional = true; st.fmt++; continue; }
        if (c == '$') {
            if (slot_idx < n_args) {
                PyErr_Format(PyExc_TypeError,
                             "%.200s%s takes %s %d positional argument%s (%d given)",
                             fname ? fname : "function", parens,
                             st.optional ? "at most" : "exactly", slot_idx,
                             slot_idx == 1 ? "" : "s", n_args);
                return parse_failed(&st, 0, fname, message);
            }
            keyword_only = true; st.optional = true; st.fmt++; continue;
        }
        if (c == ':' || c == ';') break;
        if (c == ' ' || c == '\t') { st.fmt++; continue; }

        const char *name = kwlist ? kwlist[slot_idx] : NULL;
        PyObject *arg = NULL;
        bool got_positional = false;
        bool lent = false;
        if (!keyword_only && positional_idx < n_args) {
            lent = slots != NULL;
            arg = lent ? slots[positional_idx] : fetch_arg(args, positional_idx);
            positional_idx++;
            got_positional = true;
        } else if (name && n_consumed_kw < kw_remaining) {
            lent = matched;
            arg = matched ? found[slot_idx] : _WeavePy_Kwargs_Pop(kwargs, name);
            if (arg) n_consumed_kw++;
        }
        if (!arg) {
            if (!st.optional) {
                if (name && *name) {
                    PyErr_Format(PyExc_TypeError, "%.200s%s missing required argument '%s' (pos %d)",
                                 fname ? fname : "function", parens, name, slot_idx + 1);
                } else {
                    int least = 0, all = 0;
                    count_units(fmt, &least, &all);
                    if (unnamed < least) least = unnamed;
                    PyErr_Format(PyExc_TypeError,
                                 "%.200s%s takes %s %d positional argument%s (%d given)",
                                 fname ? fname : "function", parens,
                                 least < all ? "at least" : "exactly", least,
                                 least == 1 ? "" : "s", n_args);
                }
                return parse_failed(&st, 0, fname, message);
            }
            /* Optional slot not supplied: advance the format AND consume
             * the matching va_arg destination(s) (CPython's skipitem),
             * so a later keyword-supplied unit still writes through its
             * own pointer rather than this skipped slot's. */
            skip_one(&st, ap);
            slot_idx++;
            continue;
        }
        /* An argument given by its place and by its name, too: an error once
         * the others are converted. */
        if (twice < 0 && got_positional && name && n_consumed_kw < kw_remaining) {
            PyObject *dup = matched ? Py_XNewRef(found[slot_idx]) : _WeavePy_Kwargs_Pop(kwargs, name);
            if (dup) twice = slot_idx;
            Py_XDECREF(dup);
        }
        if (parse_one(&st, arg, ap) != 0) {
            if (!lent) Py_DECREF(arg);
            return parse_failed(&st, slot_idx + 1, fname, message);
        }
        /* Same borrowed-`O` contract as the positional loop: park the
         * fetch reference on what it came from. (Never a keyword's on the
         * args tuple: the empty one stays for good.) */
        if (!lent) _WeavePy_Arg_Tether(got_positional ? args : kwargs, arg);
        slot_idx++;
    }

    /* CPython `vgetargskeywords`: surplus positional arguments are a
     * TypeError (`staticarray(1, 2, 3)` with a "|O" format must refuse). */
    if (positional_idx < n_args) {
        PyErr_Format(PyExc_TypeError,
                     "function takes at most %d positional argument%s (%d given)",
                     positional_idx, positional_idx == 1 ? "" : "s", n_args);
        return parse_failed(&st, 0, fname, message);
    }

    if (twice >= 0) {
        PyErr_Format(PyExc_TypeError,
                     "argument for %.200s%s given by name ('%s') and position (%d)",
                     fname ? fname : "function", parens, kwlist[twice], twice + 1);
        return parse_failed(&st, 0, fname, message);
    }

    /* A keyword that `kwlist` doesn't have, with CPython 3.14's text, which
     * pandas' tests match (np.datetime64(..., dtype=...) in
     * test_td_floordiv_invalid_scalar). */
    if (kwargs && n_consumed_kw < kw_remaining) {
        const char *bad = NULL;
        for (int k = 0; k < kw_remaining; k++) {
            bad = _WeavePy_Kwargs_KeyAt(kwargs, k);
            int at = 0;
            while (bad && kwlist && kwlist[at] && strcmp(kwlist[at], bad) != 0) at++;
            if (!bad || !kwlist || !kwlist[at]) break;
        }
        PyErr_Format(PyExc_TypeError, "%.200s%s got an unexpected keyword argument '%s'",
                     fname ? fname : "this function", parens, bad ? bad : "?");
        return parse_failed(&st, 0, fname, message);
    }
    return 1;
}

int PyArg_ParseTupleAndKeywords(PyObject *args, PyObject *kwargs, const char *fmt,
                                char **kwlist, ...) {
    va_list ap;
    va_start(ap, kwlist);
    int rc = parse_args_kw_from(args, kwargs, fmt, kwlist, &ap);
    va_end(ap);
    return rc;
}

int PyArg_VaParseTupleAndKeywords(PyObject *args, PyObject *kwargs, const char *fmt,
                                  char **kwlist, va_list ap) {
    /* Re-establish a real va_list local (see `PyArg_VaParse`). */
    va_list local;
    va_copy(local, ap);
    int rc = parse_args_kw_from(args, kwargs, fmt, kwlist, &local);
    va_end(local);
    return rc;
}

int PyArg_UnpackTuple(PyObject *args, const char *name, Py_ssize_t min,
                      Py_ssize_t max, ...) {
    int n = _WeavePy_Arg_Length(args);
    if (n < 0) {
        PyErr_SetString(PyExc_SystemError,
                        "PyArg_UnpackTuple() argument list is not a tuple");
        return 0;
    }
    if (n < min || (max >= 0 && n > max)) {
        Py_ssize_t bound = n < min ? min : max;
        PyErr_Format(PyExc_TypeError,
                     name ? "%s expected %s%zd argument%s, got %d"
                          : "%sunpacked tuple should have %s%zd element%s, but has %d",
                     name ? name : "", min == max ? "" : n < min ? "at least " : "at most ",
                     bound, bound == 1 ? "" : "s", n);
        return 0;
    }
    va_list ap;
    va_start(ap, max);
    for (Py_ssize_t i = 0; i < n; i++) {
        PyObject **dest = va_arg(ap, PyObject **);
        PyObject *item = fetch_arg(args, (int)i);
        if (!item) {
            va_end(ap);
            return 0;
        }
        /* CPython hands out borrowed references backed by the args
         * tuple. Our fetch may have minted a fresh box the tuple does
         * not own, so park the fetch reference on the tuple's lifetime
         * rather than dropping it (a plain DECREF could free the box
         * while the caller still holds the borrowed pointer). */
        _WeavePy_Arg_Tether(args, item);
        *dest = item;
    }
    va_end(ap);
    return 1;
}

/* --------------------------------------------------------------
 * Py_BuildValue family.
 * -------------------------------------------------------------- */

static PyObject *build_one(const char **fmt, va_list *ap);

/* What may stand between two units, and means nothing. */
static bool is_separator(char c) { return c == ',' || c == ' ' || c == ':' || c == '\t'; }

/* The values of some units: the first ones on the stack. */
#define ON_STACK 8
typedef struct {
    PyObject **at;
    Py_ssize_t n, cap;
    PyObject *few[ON_STACK];
} Items;

static void items_free(Items *items) {
    if (items->at != items->few) free(items->at);
}

/* The values up to `terminator`, or the end: -1 with an error set, and with
 * nothing to free. */
static int collect_until(const char **fmt, char terminator, Items *items,
                         va_list *ap) {
    items->at = items->few;
    items->n = 0;
    items->cap = ON_STACK;
    for (;;) {
        while (is_separator(**fmt)) (*fmt)++;
        if (**fmt == 0 || **fmt == terminator) break;
        PyObject *p = NULL;
        if (items->n == items->cap) {
            size_t bytes = (size_t)items->cap * sizeof(PyObject *);
            PyObject **more = (PyObject **)malloc(2 * bytes);
            if (!more) {
                PyErr_NoMemory();
                goto failed;
            }
            memcpy(more, items->at, bytes);
            items_free(items);
            items->at = more;
            items->cap *= 2;
        }
        p = build_one(fmt, ap);
        if (!p) goto failed;
        items->at[items->n++] = p;
    }
    if (**fmt == terminator && terminator != 0) (*fmt)++;
    return 0;
failed:
    for (Py_ssize_t i = 0; i < items->n; i++) Py_DECREF(items->at[i]);
    items_free(items);
    return -1;
}

static PyObject *build_one(const char **fmt, va_list *ap) {
    char unit = **fmt;
    if (unit == 0) {
        return _WeavePy_Build_None();
    }
    (*fmt)++;
    bool has_len = (**fmt == '#');
    switch (unit) {
        case 'i': case 'h': case 'b': case 'B': {
            int v = va_arg(*ap, int);
            return _WeavePy_Build_FromI64((long long)v);
        }
        case 'I': {
            unsigned int v = va_arg(*ap, unsigned int);
            return _WeavePy_Build_FromU64((unsigned long long)v);
        }
        case 'H': {
            /* unsigned short, promoted to int in varargs. Pillow's
             * `getextrema` returns `Py_BuildValue("HH", …)` for I;16
             * images; the missing case fell to the forgiving default and
             * yielded a (None, None) extrema tuple. */
            unsigned int v = va_arg(*ap, unsigned int);
            return _WeavePy_Build_FromU64((unsigned long long)(unsigned short)v);
        }
        case 'l': {
            long v = va_arg(*ap, long);
            return _WeavePy_Build_FromI64((long long)v);
        }
        case 'L': case 'q': {
            long long v = va_arg(*ap, long long);
            return _WeavePy_Build_FromI64(v);
        }
        case 'K': case 'Q': {
            unsigned long long v = va_arg(*ap, unsigned long long);
            return _WeavePy_Build_FromU64(v);
        }
        case 'k': {
            unsigned long v = va_arg(*ap, unsigned long);
            return _WeavePy_Build_FromU64((unsigned long long)v);
        }
        case 'n': {
            Py_ssize_t v = va_arg(*ap, Py_ssize_t);
            return _WeavePy_Build_FromI64((long long)v);
        }
        case 'f': case 'd': {
            double v = va_arg(*ap, double);
            return _WeavePy_Build_FromDouble(v);
        }
        case 'D': {
            const double *v = va_arg(*ap, const double *); /* a Py_complex */
            return PyComplex_FromDoubles(v[0], v[1]);
        }
        case 'p': {
            int v = va_arg(*ap, int);
            return PyBool_FromLong(v);
        }
        case 'c': {
            /* C int → bytes of length 1. numpy's `array_reduce` builds
             * the `_reconstruct(subtype, (0,), b'b')` pickle args with
             * `Py_BuildValue("(ONc)", …, 'b')`; the missing case fell to
             * the forgiving default and pickled `None`, so unpickling a
             * chararray raised "Can only create a chararray from string
             * data" (test_regression test_char_dump — RFC 0076 WS1). */
            int v = va_arg(*ap, int);
            char ch = (char)v;
            return _WeavePy_Build_FromBytesAndSize(&ch, 1);
        }
        case 'C': {
            /* C int (code point) → str of length 1. */
            unsigned int cp = (unsigned int)va_arg(*ap, int);
            char utf8[4];
            int n8;
            if (cp < 0x80) { utf8[0] = (char)cp; n8 = 1; }
            else if (cp < 0x800) {
                utf8[0] = (char)(0xC0 | (cp >> 6));
                utf8[1] = (char)(0x80 | (cp & 0x3F));
                n8 = 2;
            } else if (cp < 0x10000) {
                utf8[0] = (char)(0xE0 | (cp >> 12));
                utf8[1] = (char)(0x80 | ((cp >> 6) & 0x3F));
                utf8[2] = (char)(0x80 | (cp & 0x3F));
                n8 = 3;
            } else {
                utf8[0] = (char)(0xF0 | (cp >> 18));
                utf8[1] = (char)(0x80 | ((cp >> 12) & 0x3F));
                utf8[2] = (char)(0x80 | ((cp >> 6) & 0x3F));
                utf8[3] = (char)(0x80 | (cp & 0x3F));
                n8 = 4;
            }
            return _WeavePy_Build_FromStringAndSize(utf8, n8);
        }
        case 's': case 'z': case 'U': case 'y': {
            const char *s = va_arg(*ap, const char *);
            Py_ssize_t n = -1;
            if (has_len) {
                n = va_arg(*ap, Py_ssize_t);
                (*fmt)++;
            }
            if (!s) return _WeavePy_Build_None();
            if (n < 0) n = (Py_ssize_t)strlen(s);
            return unit == 'y' ? _WeavePy_Build_FromBytesAndSize(s, n)
                               : _WeavePy_Build_FromStringAndSize(s, n);
        }
        case 'O': case 'N': case 'S': {
            if (**fmt == '&') {
                typedef PyObject *(*maker_fn)(void *);
                (*fmt)++;
                maker_fn maker = va_arg(*ap, maker_fn);
                void *of = va_arg(*ap, void *);
                return maker(of);
            }
            PyObject *p = va_arg(*ap, PyObject *);
            if (!p) {
                /* What made it failed, and most likely said why. */
                if (!PyErr_Occurred()) {
                    PyErr_SetString(PyExc_SystemError, "NULL object passed to Py_BuildValue");
                }
                return NULL;
            }
            if (unit != 'N') Py_INCREF(p);
            return p;
        }
        case '(': {
            Items items;
            if (collect_until(fmt, ')', &items, ap) != 0) return NULL;
            PyObject *t = _WeavePy_Build_TupleFromArray(items.n, items.at);
            items_free(&items);
            return t;
        }
        case '[': {
            Items items;
            if (collect_until(fmt, ']', &items, ap) != 0) return NULL;
            PyObject *l = _WeavePy_Build_ListFromArray(items.n, items.at);
            items_free(&items);
            return l;
        }
        case '{': {
            Items items;
            if (collect_until(fmt, '}', &items, ap) != 0) return NULL;
            if (items.n % 2 != 0) {
                for (Py_ssize_t i = 0; i < items.n; i++) Py_DECREF(items.at[i]);
                items_free(&items);
                PyErr_SetString(PyExc_SystemError, "Bad dict format");
                return NULL;
            }
            /* The keys, and after them the values. */
            Py_ssize_t pairs = items.n / 2;
            PyObject *few[ON_STACK];
            PyObject **sides = few;
            if (items.n > ON_STACK) {
                sides = (PyObject **)malloc((size_t)items.n * sizeof(PyObject *));
                if (!sides) {
                    for (Py_ssize_t i = 0; i < items.n; i++) Py_DECREF(items.at[i]);
                    items_free(&items);
                    return PyErr_NoMemory();
                }
            }
            for (Py_ssize_t i = 0; i < pairs; i++) {
                sides[i] = items.at[2 * i];
                sides[pairs + i] = items.at[2 * i + 1];
            }
            PyObject *d = _WeavePy_Build_DictFromArrays(pairs, sides, sides + pairs);
            if (sides != few) free(sides);
            items_free(&items);
            return d;
        }
        case ',': case ' ': case ':': case '\t':
            return build_one(fmt, ap);
        default:
            PyErr_SetString(PyExc_SystemError, "bad format char passed to Py_BuildValue");
            return NULL;
    }
}

/* How many top-level units `fmt` has. A unit at depth 0 is either an alpha
 * format code (`i`, `s`, `O`, ...) or an opening bracket that begins a nested
 * tuple, list, or dict. */
static int weavepy_top_units(const char *fmt) {
    int top_units = 0;
    int depth = 0;
    for (const char *q = fmt; *q; q++) {
        if (*q == '(' || *q == '[' || *q == '{') {
            if (depth++ == 0) top_units++;
        } else if (*q == ')' || *q == ']' || *q == '}') {
            depth--;
        } else if (depth == 0 && isalpha((unsigned char)*q)) {
            top_units++;
        }
    }
    return top_units;
}

/* Shared core for Py_BuildValue / Py_VaBuildValue.
 *
 * CPython's `va_build_value` semantics: a format string with a single
 * top-level unit yields *that* unit; two or more top-level units yield
 * a *tuple* of them. Both the `...` and `va_list` entry points must
 * agree — a previous version open-coded the single-unit case in
 * `Py_VaBuildValue`, so `PyObject_CallFunction(c, "ll", a, b)` (which
 * routes through `Py_VaBuildValue`) silently dropped every argument
 * past the first and called `c` with a 1-tuple. */
static PyObject *build_value_impl(const char *fmt, va_list *ap) {
    const char *p = fmt;
    int top_units = weavepy_top_units(fmt);
    if (top_units == 0) {
        return _WeavePy_Build_None();
    }
    if (top_units == 1) {
        return build_one(&p, ap);
    }
    Items items;
    if (collect_until(&p, 0, &items, ap) != 0) return NULL;
    PyObject *result = _WeavePy_Build_TupleFromArray(items.n, items.at);
    items_free(&items);
    return result;
}

PyObject *Py_BuildValue(const char *fmt, ...) {
    if (!fmt) return _WeavePy_Build_None();
    va_list ap;
    va_start(ap, fmt);
    PyObject *result = build_value_impl(fmt, &ap);
    va_end(ap);
    return result;
}

PyObject *Py_VaBuildValue(const char *fmt, va_list ap) {
    if (!fmt) return _WeavePy_Build_None();
    /* Re-establish a real va_list local (see `PyArg_VaParse`). */
    va_list local;
    va_copy(local, ap);
    PyObject *result = build_value_impl(fmt, &local);
    va_end(local);
    return result;
}

PyObject *PyTuple_Pack(Py_ssize_t n, ...) {
    va_list ap;
    va_start(ap, n);
    if (n < 0) n = 0;
    PyObject *few[8];
    PyObject **items = few;
    if (n > 8) {
        items = (PyObject **)malloc((size_t)n * sizeof(PyObject *));
        if (!items) { va_end(ap); return PyErr_NoMemory(); }
    }
    for (Py_ssize_t i = 0; i < n; i++) {
        items[i] = va_arg(ap, PyObject *);
    }
    PyObject *t = _WeavePy_TuplePackFromArray(n, items);
    if (items != few) free(items);
    va_end(ap);
    return t;
}

/* --------------------------------------------------------------
 * PyBytes_FromFormat / PyBytes_FromFormatV.
 *
 * Mirrors CPython's `bytesobject.c` grammar exactly (which is NOT
 * C's printf): supported units are `%%`, `%c`, `%d`, `%u`, `%i`,
 * `%x`, `%s`, `%p`, with the `l`/`z` length flags on `%d`/`%u`,
 * a parsed-and-ignored width, and a `%.Ns` precision that truncates
 * the C string. `%c` range-checks [0; 255] with OverflowError. An
 * unrecognised unit copies the rest of the format verbatim from the
 * `%` and stops (so `b"%"` → `b"%"` and `b"x=%i y=%"` → `b"x=2 y=%"`).
 * `%p` is guaranteed to start `0x` regardless of the platform printf.
 * -------------------------------------------------------------- */

typedef struct {
    char *buf;
    size_t len;
    size_t cap;
} bytes_writer;

static int bw_reserve(bytes_writer *w, size_t extra) {
    if (w->len + extra <= w->cap) return 0;
    size_t cap = w->cap ? w->cap * 2 : 64;
    while (cap < w->len + extra) cap *= 2;
    char *nb = (char *)realloc(w->buf, cap);
    if (!nb) return -1;
    w->buf = nb;
    w->cap = cap;
    return 0;
}

static int bw_write(bytes_writer *w, const char *s, size_t n) {
    if (bw_reserve(w, n) != 0) return -1;
    memcpy(w->buf + w->len, s, n);
    w->len += n;
    return 0;
}

PyObject *PyBytes_FromFormatV(const char *format, va_list vargs) {
    bytes_writer w = {NULL, 0, 0};
    char buffer[64];
    const char *f;

    for (f = format; *f; f++) {
        if (*f != '%') {
            if (bw_write(&w, f, 1) != 0) goto nomem;
            continue;
        }
        const char *p = f;
        f++;
        /* ignore the width (ex: 10 in "%10s") */
        while (isdigit((unsigned char)*f)) f++;
        /* parse the precision (ex: 10 in "%.10s") */
        size_t prec = 0;
        int has_prec = 0;
        if (*f == '.') {
            has_prec = 1;
            f++;
            for (; isdigit((unsigned char)*f); f++) {
                prec = prec * 10 + (size_t)(*f - '0');
            }
        }
        /* length flags, only for the integer units (CPython parity) */
        int longflag = 0, size_tflag = 0;
        if (*f == 'l' && (f[1] == 'd' || f[1] == 'u')) { longflag = 1; f++; }
        else if (*f == 'z' && (f[1] == 'd' || f[1] == 'u')) { size_tflag = 1; f++; }

        switch (*f) {
        case '%':
            if (bw_write(&w, "%", 1) != 0) goto nomem;
            break;
        case 'c': {
            int c = va_arg(vargs, int);
            if (c < 0 || c > 255) {
                PyErr_SetString(PyExc_OverflowError,
                                "PyBytes_FromFormat(): %c format "
                                "expected an integer in range [0; 255]");
                goto error;
            }
            buffer[0] = (char)(unsigned char)c;
            if (bw_write(&w, buffer, 1) != 0) goto nomem;
            break;
        }
        case 'd': {
            int n;
            if (longflag) n = snprintf(buffer, sizeof(buffer), "%ld", va_arg(vargs, long));
            else if (size_tflag) n = snprintf(buffer, sizeof(buffer), "%zd", va_arg(vargs, Py_ssize_t));
            else n = snprintf(buffer, sizeof(buffer), "%d", va_arg(vargs, int));
            if (n > 0 && bw_write(&w, buffer, (size_t)n) != 0) goto nomem;
            break;
        }
        case 'u': {
            int n;
            if (longflag) n = snprintf(buffer, sizeof(buffer), "%lu", va_arg(vargs, unsigned long));
            else if (size_tflag) n = snprintf(buffer, sizeof(buffer), "%zu", va_arg(vargs, size_t));
            else n = snprintf(buffer, sizeof(buffer), "%u", va_arg(vargs, unsigned int));
            if (n > 0 && bw_write(&w, buffer, (size_t)n) != 0) goto nomem;
            break;
        }
        case 'i': {
            int n = snprintf(buffer, sizeof(buffer), "%i", va_arg(vargs, int));
            if (n > 0 && bw_write(&w, buffer, (size_t)n) != 0) goto nomem;
            break;
        }
        case 'x': {
            int n = snprintf(buffer, sizeof(buffer), "%x", va_arg(vargs, int));
            if (n > 0 && bw_write(&w, buffer, (size_t)n) != 0) goto nomem;
            break;
        }
        case 's': {
            const char *s = va_arg(vargs, const char *);
            size_t n = strlen(s ? s : "");
            if (has_prec && n > prec) n = prec;
            if (s && bw_write(&w, s, n) != 0) goto nomem;
            break;
        }
        case 'p': {
            int n = snprintf(buffer, sizeof(buffer), "%p", va_arg(vargs, void *));
            if (n <= 0) break;
            /* CPython guarantees a leading "0x" whatever the libc does. */
            if (buffer[1] == 'X') {
                buffer[1] = 'x';
            }
            else if (buffer[1] != 'x') {
                memmove(buffer + 2, buffer, (size_t)n);
                buffer[0] = '0';
                buffer[1] = 'x';
                n += 2;
            }
            if (bw_write(&w, buffer, (size_t)n) != 0) goto nomem;
            break;
        }
        default: {
            /* Invalid format unit: copy the rest verbatim and stop. */
            size_t n = strlen(p);
            if (bw_write(&w, p, n) != 0) goto nomem;
            goto done;
        }
        }
    }
done:;
    PyObject *result = _WeavePy_Build_FromBytesAndSize(w.buf ? w.buf : "", (Py_ssize_t)w.len);
    free(w.buf);
    return result;
nomem:
    PyErr_SetString(PyExc_MemoryError, "PyBytes_FromFormat(): out of memory");
error:
    free(w.buf);
    return NULL;
}

PyObject *PyBytes_FromFormat(const char *format, ...) {
    va_list ap;
    va_start(ap, format);
    PyObject *r = PyBytes_FromFormatV(format, ap);
    va_end(ap);
    return r;
}

/* --------------------------------------------------------------
 * String / error formatters.
 * -------------------------------------------------------------- */

static void wpy_append(char *buf, size_t bufsize, size_t *pos, const char *s, size_t len) {
    if (*pos + 1 >= bufsize || s == NULL) {
        return;
    }
    size_t room = bufsize - 1 - *pos;
    size_t copy = len < room ? len : room;
    memcpy(buf + *pos, s, copy);
    *pos += copy;
    buf[*pos] = '\0';
}

/* CPython's `PyUnicode_FromFormat` / `PyErr_Format` accept a printf-like
 * grammar that is *not* C's printf: it adds object conversions (`%S` str,
 * `%R` repr, `%A` ascii, `%U` unicode, `%V` unicode-or-fallback, `%T`
 * fully-qualified type name) and only a documented subset of the integer
 * family. C's `vsnprintf` mangles `%R` (prints a literal `R` and consumes
 * no argument), so we must walk the format ourselves: object specs are
 * rendered by calling the object protocol and the result is spliced in
 * (honouring width/precision); standard specs are reconstructed verbatim
 * and handed to `snprintf` one directive at a time with the correctly
 * typed argument peeled off the `va_list`. */

/* CPython 3.14 unicode_fromformat_write_utf8: a `%.Ns` precision counts
 * *bytes*; when it cuts the input short (len == precision) and the tail
 * is an incomplete UTF-8 sequence, that tail is dropped rather than
 * decoded to U+FFFD ("%.6s" of "abc[\xe2\x82\xac]" is "abc[" while
 * "%.5s" of "abc[\xff]" keeps the replacement char, test_from_format).
 * Returns the byte length to splice. */
static size_t wpy_utf8_precision_len(const char *s, int limit) {
    if (limit < 0) limit = 0;
    size_t len = 0;
    while (len < (size_t)limit && s[len]) len++;
    if (len == (size_t)limit && len > 0) {
        size_t lead = len;
        while (lead > 0 && ((unsigned char)s[lead - 1] & 0xC0) == 0x80) {
            lead--;
        }
        if (lead > 0) {
            unsigned char b = (unsigned char)s[lead - 1];
            size_t need = (b & 0xE0) == 0xC0 ? 2
                        : (b & 0xF0) == 0xE0 ? 3
                        : (b & 0xF8) == 0xF0 ? 4 : 1;
            if (need > 1 && len - (lead - 1) < need) {
                len = lead - 1;
            }
        }
    }
    return len;
}

static int weavepy_format_into(char *buf, size_t bufsize, const char *fmt, va_list ap) {
    if (bufsize == 0) {
        return 0;
    }
    size_t pos = 0;
    buf[0] = '\0';
    const char *p = fmt;
    char tmp[8192];
    while (*p) {
        if (*p != '%') {
            size_t run = strcspn(p, "%");
            wpy_append(buf, bufsize, &pos, p, run);
            p += run;
            continue;
        }
        const char *start = p;
        p++; /* skip '%' */
        /* The commonest directives, bare: %s, %d, %i, %zd, %ld, %u, %zu. */
        {
            const char *q = p;
            char size = 0;
            if (*q == 'z' || *q == 'l') size = *q++;
            if (*q == 's' && !size) {
                const char *text = va_arg(ap, const char *);
                if (text == NULL) text = "(null)";
                wpy_append(buf, bufsize, &pos, text, strlen(text));
                p = q + 1;
                continue;
            }
            if (*q == 'd' || *q == 'i' || *q == 'u') {
                int minus = 0;
                unsigned long long m;
                if (*q == 'u') {
                    m = size == 'z' ? va_arg(ap, size_t)
                        : size == 'l' ? va_arg(ap, unsigned long)
                                      : va_arg(ap, unsigned int);
                } else {
                    long long v = size == 'z' ? va_arg(ap, Py_ssize_t)
                                  : size == 'l' ? va_arg(ap, long)
                                                : va_arg(ap, int);
                    minus = v < 0;
                    m = minus ? 0ULL - (unsigned long long)v
                              : (unsigned long long)v;
                }
                char digits[24];
                size_t at = sizeof(digits);
                do {
                    digits[--at] = (char)('0' + m % 10);
                    m /= 10;
                } while (m);
                if (minus) digits[--at] = '-';
                wpy_append(buf, bufsize, &pos, digits + at,
                           sizeof(digits) - at);
                p = q + 1;
                continue;
            }
        }
        if (*p == '%') {
            wpy_append(buf, bufsize, &pos, "%", 1);
            p++;
            continue;
        }
        /* flags — CPython accepts '-' (left-justify), '0' (zero-pad) and
         * '#' (the %#T / %#N separator); anything else ('+', ' ') lands
         * on the conversion switch and raises SystemError below
         * (test_from_format "%+i"). */
        char flags[8];
        int nf = 0;
        while (*p && strchr("-0#", *p)) {
            if (nf < 7) flags[nf++] = *p;
            p++;
        }
        flags[nf] = '\0';
        /* width */
        char width[16];
        int nw = 0;
        int width_star = 0;
        if (*p == '*') {
            width_star = 1;
            p++;
        } else {
            while (isdigit((unsigned char)*p)) {
                if (nw < 15) width[nw++] = *p;
                p++;
            }
        }
        width[nw] = '\0';
        /* precision */
        char prec[16];
        int npr = 0;
        int prec_star = 0;
        int has_prec = 0;
        if (*p == '.') {
            has_prec = 1;
            p++;
            if (*p == '*') {
                prec_star = 1;
                p++;
            } else {
                while (isdigit((unsigned char)*p)) {
                    if (npr < 15) prec[npr++] = *p;
                    p++;
                }
            }
        }
        prec[npr] = '\0';
        /* length modifiers */
        char length[4];
        int nl = 0;
        while (*p && strchr("hljztL", *p)) {
            if (nl < 3) length[nl++] = *p;
            p++;
        }
        length[nl] = '\0';
        char conv = *p;
        if (conv == '\0') {
            /* Dangling '%' (or trailing width/precision/length):
             * CPython raises SystemError (test_from_format "%", "%0",
             * "%.", "%l", ...). */
            PyErr_Format(PyExc_SystemError, "invalid format string: %s",
                         start);
            return -2;
        }
        p++;

        /* Object conversions: render via the object protocol, then apply
         * width/precision by reformatting the resulting C string with a
         * synthesised `%[flags][width][.prec]s` directive. */
        if (conv == 'S' || conv == 'R' || conv == 'A' || conv == 'U' ||
            conv == 'V' || conv == 'T' || conv == 'N') {
            int wv = 0, pv = 0;
            if (width_star) wv = va_arg(ap, int);
            if (prec_star) pv = va_arg(ap, int);
            PyObject *owned = NULL;
            const char *cs = NULL;
            /* A %V that fell back to its C string behaves like %s:
             * precision counts *bytes* of the raw UTF-8 (decoded with
             * "replace" at the end), not code points. */
            int cs_is_cstr = 0;
            char wtmp[8192];
            if (conv == 'V') {
                PyObject *o = va_arg(ap, PyObject *);
                if (nl >= 1 && length[0] == 'l') {
                    /* %lV — the fallback is a wchar_t* (CPython's
                     * longflag → PyUnicode_FromWideChar); precision
                     * counts code points like %ls. */
                    const wchar_t *wfb = va_arg(ap, const wchar_t *);
                    if (o) {
                        owned = PyObject_Str(o);
                        cs = owned ? PyUnicode_AsUTF8(owned) : NULL;
                    } else if (wfb != NULL) {
                        size_t tn = 0;
                        for (const wchar_t *w = wfb;
                             *w && tn + 4 < sizeof(wtmp); w++) {
                            unsigned int cp = (unsigned int)*w;
                            if (cp < 0x80) {
                                wtmp[tn++] = (char)cp;
                            } else if (cp < 0x800) {
                                wtmp[tn++] = (char)(0xC0 | (cp >> 6));
                                wtmp[tn++] = (char)(0x80 | (cp & 0x3F));
                            } else if (cp < 0x10000) {
                                wtmp[tn++] = (char)(0xE0 | (cp >> 12));
                                wtmp[tn++] = (char)(0x80 | ((cp >> 6) & 0x3F));
                                wtmp[tn++] = (char)(0x80 | (cp & 0x3F));
                            } else {
                                wtmp[tn++] = (char)(0xF0 | (cp >> 18));
                                wtmp[tn++] = (char)(0x80 | ((cp >> 12) & 0x3F));
                                wtmp[tn++] = (char)(0x80 | ((cp >> 6) & 0x3F));
                                wtmp[tn++] = (char)(0x80 | (cp & 0x3F));
                            }
                        }
                        wtmp[tn] = '\0';
                        cs = wtmp;
                    }
                } else {
                    const char *fb = va_arg(ap, const char *);
                    if (o) {
                        owned = PyObject_Str(o);
                        cs = owned ? PyUnicode_AsUTF8(owned) : fb;
                    } else {
                        cs = fb;
                        cs_is_cstr = 1;
                    }
                }
            } else if (conv == 'T' || conv == 'N') {
                /* %T — the fully-qualified name of the argument's type;
                 * %N — same, but the argument *is* the type. The name is
                 * module.qualname with a "builtins" module omitted, and
                 * ':' instead of '.' under the '#' flag (CPython 3.13's
                 * _PyType_GetFullyQualifiedName). */
                PyObject *o = va_arg(ap, PyObject *);
                PyObject *t = NULL;
                if (conv == 'N') {
                    int is_type =
                        o ? PyObject_IsInstance(o, (PyObject *)&PyType_Type)
                          : 0;
                    if (is_type <= 0) {
                        PyErr_Clear();
                        PyErr_SetString(PyExc_TypeError,
                                        "%N argument must be a type");
                        return -2;
                    }
                    t = o;
                } else {
                    t = o ? (PyObject *)Py_TYPE(o) : NULL;
                }
                if (t == NULL) {
                    cs = "NULL";
                } else {
                    PyObject *mod = PyObject_GetAttrString(t, "__module__");
                    PyObject *qual = PyObject_GetAttrString(t, "__qualname__");
                    const char *mods = mod ? PyUnicode_AsUTF8(mod) : NULL;
                    const char *quals = qual ? PyUnicode_AsUTF8(qual) : NULL;
                    if (mods == NULL || quals == NULL) PyErr_Clear();
                    if (quals == NULL) {
                        owned = PyType_GetName((PyTypeObject *)t);
                        cs = owned ? PyUnicode_AsUTF8(owned) : "NULL";
                    } else if (mods == NULL || strcmp(mods, "builtins") == 0) {
                        snprintf(wtmp, sizeof(wtmp), "%s", quals);
                        cs = wtmp;
                    } else {
                        char sep = (strchr(flags, '#') != NULL) ? ':' : '.';
                        snprintf(wtmp, sizeof(wtmp), "%s%c%s", mods, sep,
                                 quals);
                        cs = wtmp;
                    }
                    Py_XDECREF(mod);
                    Py_XDECREF(qual);
                }
            } else {
                PyObject *o = va_arg(ap, PyObject *);
                if (o == NULL) {
                    cs = "NULL";
                } else if (conv == 'S') {
                    owned = PyObject_Str(o);
                    cs = owned ? PyUnicode_AsUTF8(owned) : NULL;
                } else if (conv == 'R') {
                    owned = PyObject_Repr(o);
                    cs = owned ? PyUnicode_AsUTF8(owned) : NULL;
                } else if (conv == 'A') {
                    owned = PyObject_ASCII(o);
                    cs = owned ? PyUnicode_AsUTF8(owned) : NULL;
                } else { /* 'U' */
                    cs = PyUnicode_AsUTF8(o);
                }
            }
            if (cs == NULL) cs = "<error>";
            /* Width and precision count *code points*, not bytes (CPython
             * measures the unicode result — "%.3R" of '\u20acABCDEF' is
             * "'\u20acA", test_from_format), so truncate and pad along
             * UTF-8 character boundaries. */
            {
                size_t cs_len = strlen(cs);
                if (has_prec) {
                    int limit = prec_star ? pv : atoi(prec);
                    if (limit < 0) limit = 0;
                    if (cs_is_cstr) {
                        cs_len = wpy_utf8_precision_len(cs, limit);
                    } else {
                        size_t i = 0;
                        int count = 0;
                        while (i < cs_len && count < limit) {
                            i++;
                            while (i < cs_len &&
                                   ((unsigned char)cs[i] & 0xC0) == 0x80) {
                                i++;
                            }
                            count++;
                        }
                        cs_len = i;
                    }
                }
                int nchars = 0;
                for (size_t i = 0; i < cs_len; i++) {
                    if (((unsigned char)cs[i] & 0xC0) != 0x80) nchars++;
                }
                int want = width_star ? wv : (nw ? atoi(width) : 0);
                int padn = want > nchars ? want - nchars : 0;
                int left_align = (strchr(flags, '-') != NULL);
                if (!left_align) {
                    for (int k = 0; k < padn; k++)
                        wpy_append(buf, bufsize, &pos, " ", 1);
                }
                wpy_append(buf, bufsize, &pos, cs, cs_len);
                if (left_align) {
                    for (int k = 0; k < padn; k++)
                        wpy_append(buf, bufsize, &pos, " ", 1);
                }
            }
            Py_XDECREF(owned);
            continue;
        }

        /* Standard C conversions: rebuild the directive verbatim and hand
         * it to snprintf with a correctly typed argument. */
        char dir[48];
        {
            size_t dl = (size_t)(p - start);
            if (dl >= sizeof(dir)) dl = sizeof(dir) - 1;
            memcpy(dir, start, dl);
            dir[dl] = '\0';
        }
        int wv = 0, pv = 0;
        if (width_star) wv = va_arg(ap, int);
        if (prec_star) pv = va_arg(ap, int);
        int n = 0;
        int is_ll = (nl >= 2 && length[0] == 'l' && length[1] == 'l');
        int is_l = (nl == 1 && length[0] == 'l');
        int is_z = (nl >= 1 && length[0] == 'z');
        int is_j = (nl >= 1 && length[0] == 'j');
        int is_t = (nl >= 1 && length[0] == 't');
#define WPY_SNPRINTF(argexpr)                                                  \
    do {                                                                       \
        if (width_star && prec_star)                                           \
            n = snprintf(tmp, sizeof(tmp), dir, wv, pv, argexpr);              \
        else if (width_star || prec_star)                                      \
            n = snprintf(tmp, sizeof(tmp), dir, (width_star ? wv : pv),        \
                         argexpr);                                             \
        else                                                                   \
            n = snprintf(tmp, sizeof(tmp), dir, argexpr);                      \
    } while (0)
        switch (conv) {
            case 'd':
            case 'i': {
                if (is_ll) {
                    WPY_SNPRINTF(va_arg(ap, long long));
                } else if (is_l) {
                    WPY_SNPRINTF(va_arg(ap, long));
                } else if (is_z) {
                    WPY_SNPRINTF(va_arg(ap, Py_ssize_t));
                } else if (is_j) {
                    WPY_SNPRINTF(va_arg(ap, intmax_t));
                } else if (is_t) {
                    WPY_SNPRINTF(va_arg(ap, ptrdiff_t));
                } else {
                    WPY_SNPRINTF(va_arg(ap, int));
                }
                break;
            }
            case 'u':
            case 'o':
            case 'x':
            case 'X': {
                if (is_ll) {
                    WPY_SNPRINTF(va_arg(ap, unsigned long long));
                } else if (is_l) {
                    WPY_SNPRINTF(va_arg(ap, unsigned long));
                } else if (is_z) {
                    WPY_SNPRINTF(va_arg(ap, size_t));
                } else if (is_j) {
                    WPY_SNPRINTF(va_arg(ap, uintmax_t));
                } else if (is_t) {
                    WPY_SNPRINTF(va_arg(ap, size_t));
                } else {
                    WPY_SNPRINTF(va_arg(ap, unsigned int));
                }
                break;
            }
            case 'c': {
                /* CPython's %c takes a Unicode ordinal, not a C char:
                 * range-check against MAX_UNICODE and splice the UTF-8
                 * encoding in (test_from_format checks U+ABCD and
                 * U+10FFFF, and OverflowError past the range). */
                int ordinal = va_arg(ap, int);
                if (ordinal < 0 || ordinal > 0x10FFFF) {
                    PyErr_SetString(PyExc_OverflowError,
                                    "character argument not in range(0x110000)");
                    return -2;
                }
                unsigned int cp = (unsigned int)ordinal;
                n = 0;
                if (cp < 0x80) {
                    tmp[n++] = (char)cp;
                } else if (cp < 0x800) {
                    tmp[n++] = (char)(0xC0 | (cp >> 6));
                    tmp[n++] = (char)(0x80 | (cp & 0x3F));
                } else if (cp < 0x10000) {
                    tmp[n++] = (char)(0xE0 | (cp >> 12));
                    tmp[n++] = (char)(0x80 | ((cp >> 6) & 0x3F));
                    tmp[n++] = (char)(0x80 | (cp & 0x3F));
                } else {
                    tmp[n++] = (char)(0xF0 | (cp >> 18));
                    tmp[n++] = (char)(0x80 | ((cp >> 12) & 0x3F));
                    tmp[n++] = (char)(0x80 | ((cp >> 6) & 0x3F));
                    tmp[n++] = (char)(0x80 | (cp & 0x3F));
                }
                break;
            }
            case 'e':
            case 'E':
            case 'f':
            case 'F':
            case 'g':
            case 'G': {
                WPY_SNPRINTF(va_arg(ap, double));
                break;
            }
            case 's': {
                if (is_ll || is_z || is_j || is_t) {
                    /* Only the wide 'l' modifier is valid on %s
                     * (test_from_format "%lls", "%zs"). */
                    PyErr_Format(PyExc_SystemError,
                                 "invalid format string: %s", start);
                    return -2;
                }
                if (is_l) {
                    /* %ls — a wchar_t* argument (CPython's longflag):
                     * precision counts wide chars, width pads by code
                     * points (test_from_format "%5ls"). wchar_t is
                     * UTF-32 on unix. */
                    const wchar_t *ws = va_arg(ap, const wchar_t *);
                    if (ws == NULL) ws = L"";
                    int limit = -1;
                    if (has_prec) limit = prec_star ? pv : atoi(prec);
                    size_t tn = 0;
                    int nchars = 0;
                    for (const wchar_t *w = ws;
                         *w && (limit < 0 || nchars < limit) &&
                         tn + 4 < sizeof(tmp);
                         w++, nchars++) {
                        unsigned int cp = (unsigned int)*w;
                        if (cp < 0x80) {
                            tmp[tn++] = (char)cp;
                        } else if (cp < 0x800) {
                            tmp[tn++] = (char)(0xC0 | (cp >> 6));
                            tmp[tn++] = (char)(0x80 | (cp & 0x3F));
                        } else if (cp < 0x10000) {
                            tmp[tn++] = (char)(0xE0 | (cp >> 12));
                            tmp[tn++] = (char)(0x80 | ((cp >> 6) & 0x3F));
                            tmp[tn++] = (char)(0x80 | (cp & 0x3F));
                        } else {
                            tmp[tn++] = (char)(0xF0 | (cp >> 18));
                            tmp[tn++] = (char)(0x80 | ((cp >> 12) & 0x3F));
                            tmp[tn++] = (char)(0x80 | ((cp >> 6) & 0x3F));
                            tmp[tn++] = (char)(0x80 | (cp & 0x3F));
                        }
                    }
                    int want = width_star ? wv : (nw ? atoi(width) : 0);
                    int padn = want > nchars ? want - nchars : 0;
                    int left_align = (strchr(flags, '-') != NULL);
                    if (!left_align) {
                        for (int k = 0; k < padn; k++)
                            wpy_append(buf, bufsize, &pos, " ", 1);
                    }
                    wpy_append(buf, bufsize, &pos, tmp, tn);
                    if (left_align) {
                        for (int k = 0; k < padn; k++)
                            wpy_append(buf, bufsize, &pos, " ", 1);
                    }
                    n = 0; /* already appended */
                } else if (has_prec) {
                    /* Byte-counted precision with the 3.14 incomplete-tail
                     * rule (wpy_utf8_precision_len); width pads by code
                     * point. */
                    const char *s = va_arg(ap, const char *);
                    if (s == NULL) s = "(null)";
                    int limit = prec_star ? pv : atoi(prec);
                    size_t len = wpy_utf8_precision_len(s, limit);
                    int nchars = 0;
                    for (size_t i = 0; i < len; i++) {
                        if (((unsigned char)s[i] & 0xC0) != 0x80) nchars++;
                    }
                    int want = width_star ? wv : (nw ? atoi(width) : 0);
                    int padn = want > nchars ? want - nchars : 0;
                    int left_align = (strchr(flags, '-') != NULL);
                    if (!left_align) {
                        for (int k = 0; k < padn; k++)
                            wpy_append(buf, bufsize, &pos, " ", 1);
                    }
                    wpy_append(buf, bufsize, &pos, s, len);
                    if (left_align) {
                        for (int k = 0; k < padn; k++)
                            wpy_append(buf, bufsize, &pos, " ", 1);
                    }
                    n = 0; /* already appended */
                } else {
                    WPY_SNPRINTF(va_arg(ap, const char *));
                }
                break;
            }
            case 'p': {
                WPY_SNPRINTF(va_arg(ap, void *));
                break;
            }
            default: {
                /* Unknown conversion (including '%' after flags/width,
                 * "%+i", "%1abc"): SystemError, like CPython. */
                PyErr_Format(PyExc_SystemError, "invalid format string: %s",
                             start);
                return -2;
            }
        }
#undef WPY_SNPRINTF
        /* CPython zero-pads a numeric conversion to *width* even when a
         * precision is present ("%010.7i" of 123 is "0000000123"); C's
         * printf switches to space padding there, so re-pad by hand. */
        if (n > 0 && has_prec && strchr(flags, '0') != NULL &&
            (conv == 'd' || conv == 'i' || conv == 'u' || conv == 'o' ||
             conv == 'x' || conv == 'X')) {
            int want = width_star ? wv : (nw ? atoi(width) : 0);
            int lead = 0;
            while (lead < n && tmp[lead] == ' ') lead++;
            int body = n - lead;
            if (want > body && lead > 0) {
                int sign = (tmp[lead] == '-' || tmp[lead] == '+') ? 1 : 0;
                if (sign) {
                    wpy_append(buf, bufsize, &pos, tmp + lead, 1);
                    lead++;
                    body--;
                }
                for (int k = body; k < want - sign; k++)
                    wpy_append(buf, bufsize, &pos, "0", 1);
                wpy_append(buf, bufsize, &pos, tmp + lead, (size_t)body);
                n = 0; /* consumed */
            }
        }
        if (n > 0) {
            wpy_append(buf, bufsize, &pos, tmp, (size_t)n);
        }
    }
    return (int)pos;
}

PyObject *PyUnicode_FromFormatV(const char *fmt, va_list ap) {
    /* CPython validates the format string up front: it must be pure
     * ASCII (unicode_fromformat_arg rejects the first byte >= 0x80 with
     * this exact ValueError — test_capi.test_unicode.test_from_format). */
    for (const unsigned char *q = (const unsigned char *)fmt; *q; q++) {
        if (*q >= 0x80) {
            PyErr_Format(PyExc_ValueError,
                         "PyUnicode_FromFormatV() expects an ASCII-encoded "
                         "format string, got a non-ASCII byte: 0x%02x",
                         (int)*q);
            return NULL;
        }
    }
    char buf[8192];
    int n = weavepy_format_into(buf, sizeof(buf), fmt, ap);
    if (n == -2) {
        /* A directive raised (e.g. %c ordinal out of range). */
        return NULL;
    }
    if (n < 0) {
        return _WeavePy_Build_None();
    }
    /* CPython decodes %s splices with errors="replace"
     * (unicode_fromformat_arg), so a precision-truncated UTF-8 sequence
     * becomes U+FFFD instead of raising (test_from_format "%.5s"). */
    return PyUnicode_DecodeUTF8(buf, (Py_ssize_t)n, "replace");
}

PyObject *PyUnicode_FromFormat(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    PyObject *p = PyUnicode_FromFormatV(fmt, ap);
    va_end(ap);
    return p;
}

PyObject *PyErr_FormatV(PyObject *ty, const char *fmt, va_list ap) {
    /* CPython routes through PyUnicode_FromFormatV: a non-ASCII format
     * string raises ValueError, and a directive that raises (e.g. %c
     * ordinal out of range -> OverflowError) leaves *that* exception
     * set instead of `ty` (test_capi.test_exceptions test_format). */
    for (const unsigned char *q = (const unsigned char *)fmt; *q; q++) {
        if (*q >= 0x80) {
            PyErr_Format(PyExc_ValueError,
                         "PyUnicode_FromFormatV() expects an ASCII-encoded "
                         "format string, got a non-ASCII byte: 0x%02x",
                         (int)*q);
            return NULL;
        }
    }
    char buf[4096];
    int n = weavepy_format_into(buf, sizeof(buf), fmt, ap);
    if (n == -2) {
        /* A directive raised; keep its exception. */
        return NULL;
    }
    if (n < 0) {
        _WeavePy_Format_Set(ty, "<format error>", 14);
    } else {
        _WeavePy_Format_Set(ty, buf, (Py_ssize_t)n);
    }
    return NULL;
}

PyObject *PyErr_Format(PyObject *ty, const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    PyObject *r = PyErr_FormatV(ty, fmt, ap);
    va_end(ap);
    return r;
}

/* PySys_WriteStdout / PySys_WriteStderr / PySys_FormatStdout /
 * PySys_FormatStderr — printf-formatted writes to the *Python-level*
 * sys.stdout / sys.stderr (so `support.captured_output` sees them),
 * falling back to the C stream when the attribute is missing or the
 * write fails (test_capi.test_sys). The Write* pair mirrors CPython's
 * `sys_write`: C vsnprintf into a 1001-byte buffer, with a literal
 * "... truncated" tail on overflow. The Format* pair mirrors
 * `sys_format`: the PyUnicode_FromFormatV grammar, unlimited length. */
static void weavepy_sys_write_str(const char *name, FILE *fp, const char *text) {
    PyObject *file = PySys_GetObject(name); /* borrowed */
    if (file != NULL && file != Py_None) {
        PyObject *res = PyObject_CallMethod(file, "write", "s", text);
        if (res != NULL) {
            Py_DECREF(res);
            return;
        }
        PyErr_Clear();
    }
    fputs(text, fp);
}

static void weavepy_sys_write(const char *name, FILE *fp, const char *format, va_list va) {
    char buffer[1001];
    int written = vsnprintf(buffer, sizeof(buffer), format, va);
    weavepy_sys_write_str(name, fp, buffer);
    if (written < 0 || (size_t)written >= sizeof(buffer)) {
        weavepy_sys_write_str(name, fp, "... truncated");
    }
}

void PySys_WriteStdout(const char *format, ...) {
    va_list va;
    va_start(va, format);
    weavepy_sys_write("stdout", stdout, format, va);
    va_end(va);
}

void PySys_WriteStderr(const char *format, ...) {
    va_list va;
    va_start(va, format);
    weavepy_sys_write("stderr", stderr, format, va);
    va_end(va);
}

static void weavepy_sys_format(const char *name, FILE *fp, const char *format, va_list va) {
    PyObject *text = PyUnicode_FromFormatV(format, va);
    if (text == NULL) {
        PyErr_Clear();
        return;
    }
    PyObject *file = PySys_GetObject(name); /* borrowed */
    if (file != NULL && file != Py_None) {
        PyObject *res = PyObject_CallMethod(file, "write", "O", text);
        if (res != NULL) {
            Py_DECREF(res);
            Py_DECREF(text);
            return;
        }
        PyErr_Clear();
    }
    const char *cs = PyUnicode_AsUTF8(text);
    if (cs != NULL) {
        fputs(cs, fp);
    } else {
        PyErr_Clear();
    }
    Py_DECREF(text);
}

void PySys_FormatStdout(const char *format, ...) {
    va_list va;
    va_start(va, format);
    weavepy_sys_format("stdout", stdout, format, va);
    va_end(va);
}

void PySys_FormatStderr(const char *format, ...) {
    va_list va;
    va_start(va, format);
    weavepy_sys_format("stderr", stderr, format, va);
    va_end(va);
}

/* PyErr_FormatUnraisable (3.13) — report-and-swallow: CPython routes the
 * formatted message plus the pending exception to sys.unraisablehook.
 * WeavePy prints the message to stderr and discards the pending error,
 * matching the "must not propagate" contract (cffi teardown paths). */
void PyErr_FormatUnraisable(const char *fmt, ...) {
    char buf[4096];
    va_list ap;
    va_start(ap, fmt);
    int n = weavepy_format_into(buf, sizeof(buf), fmt, ap);
    va_end(ap);
    if (n > 0) {
        fprintf(stderr, "%s\n", buf);
    }
    PyErr_Clear();
}

/* _PyErr_FormatFromCause — raise a freshly-formatted exception whose
 * __cause__/__context__ is the previously-pending one (CPython's
 * "raise X from err" shape, used by mypyc's import-failure paths).
 * The detach/re-attach pair lives in Rust (mypyc_tail.rs). */
extern PyObject *_WeavePy_FetchForCause(void);
extern void _WeavePy_ApplyCause(PyObject *cause);

PyObject *_PyErr_FormatFromCause(PyObject *ty, const char *fmt, ...) {
    PyObject *cause = _WeavePy_FetchForCause();
    va_list ap;
    va_start(ap, fmt);
    (void)PyErr_FormatV(ty, fmt, ap);
    va_end(ap);
    _WeavePy_ApplyCause(cause);
    return NULL;
}

/* --------------------------------------------------------------
 * 3.14 variadic entry points (RFC 0077 WS12).
 * -------------------------------------------------------------- */

/* PyUnicodeWriter_Format(writer, format, ...) — format through
 * PyUnicode_FromFormatV and append the result with the Rust writer
 * (abi314.rs); an error leaves the writer untouched so the caller can
 * retry (test_capi.test_unicode test_recover_error). */
typedef struct PyUnicodeWriter PyUnicodeWriter;
extern int PyUnicodeWriter_WriteStr(PyUnicodeWriter *writer, PyObject *obj);

int PyUnicodeWriter_Format(PyUnicodeWriter *writer, const char *format, ...) {
    va_list ap;
    va_start(ap, format);
    PyObject *s = PyUnicode_FromFormatV(format, ap);
    va_end(ap);
    if (!s) {
        return -1;
    }
    int rc = PyUnicodeWriter_WriteStr(writer, s);
    Py_DECREF(s);
    return rc;
}

/* PySys_Audit(event, format, ...) — build the argument tuple with
 * Py_VaBuildValue (a NULL format audits with no arguments; a single
 * non-tuple value is wrapped) and hand it to PySys_AuditTuple. */
extern int PySys_AuditTuple(const char *event, PyObject *args);

int PySys_Audit(const char *event, const char *format, ...) {
    PyObject *args = NULL;
    if (format && *format) {
        va_list ap;
        va_start(ap, format);
        args = Py_VaBuildValue(format, ap);
        va_end(ap);
        if (!args) {
            return -1;
        }
        if (!PyTuple_Check(args)) {
            PyObject *one = PyTuple_Pack(1, args);
            Py_DECREF(args);
            if (!one) {
                return -1;
            }
            args = one;
        }
    }
    int rc = PySys_AuditTuple(event, args);
    Py_XDECREF(args);
    return rc;
}

/* --------------------------------------------------------------
 * Variadic convenience callers.
 * -------------------------------------------------------------- */

#define WEAVEPY_FEW_ARGS 12

/* The arguments that `fmt` describes, each with a reference of the caller's,
 * from `few[1]` on, or in a block of their own if they don't fit there, where
 * the first place is left free as well. A lone tuple is the whole of the
 * arguments, as in CPython, and comes back in `*whole`. Returns their number,
 * or -1 with the exception set. */
static Py_ssize_t weavepy_format_args(const char *fmt, va_list *ap, PyObject **few,
                                      PyObject ***items, PyObject **whole) {
    *items = few;
    *whole = NULL;
    if (!fmt || !*fmt) return 0;
    int units = weavepy_top_units(fmt);
    PyObject **into = few;
    if (units > WEAVEPY_FEW_ARGS) {
        into = (PyObject **)malloc((size_t)(units + 1) * sizeof(PyObject *));
        if (!into) {
            PyErr_NoMemory();
            return -1;
        }
    }
    const char *p = fmt;
    Py_ssize_t n = 0;
    while (n < units && *p) {
        PyObject *one = build_one(&p, ap);
        if (!one) {
            while (n > 0) Py_DECREF(into[n--]);
            if (into != few) free(into);
            return -1;
        }
        into[++n] = one;
    }
    if (n == 1 && units == 1 && PyTuple_Check(into[1])) {
        *whole = into[1];
        return 0;
    }
    *items = into;
    return n;
}

static void weavepy_drop_args(PyObject **items, Py_ssize_t n, PyObject **few) {
    for (Py_ssize_t i = 1; i <= n; i++) Py_DECREF(items[i]);
    if (items != few) free(items);
}

static PyObject *call_function_with(PyObject *callable, const char *fmt, va_list *ap) {
    PyObject *few[WEAVEPY_FEW_ARGS + 1], **items, *whole;
    Py_ssize_t n = weavepy_format_args(fmt, ap, few, &items, &whole);
    if (n < 0) return NULL;
    PyObject *result;
    if (whole) {
        result = PyObject_Call(callable, whole, NULL);
        Py_DECREF(whole);
        return result;
    }
    result = PyObject_Vectorcall(callable, items + 1, (size_t)n, NULL);
    weavepy_drop_args(items, n, few);
    return result;
}

PyObject *PyObject_CallFunction(PyObject *callable, const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    PyObject *result = call_function_with(callable, fmt, &ap);
    va_end(ap);
    return result;
}

extern PyObject *_WeavePy_CallMethodNamed(const char *name, PyObject *const *args,
                                          size_t nargs);

static PyObject *call_method_with(PyObject *target, const char *name, const char *fmt,
                                  va_list *ap) {
    if (!target || !name) return NULL;
    PyObject *few[WEAVEPY_FEW_ARGS + 1], **items, *whole;
    Py_ssize_t n = weavepy_format_args(fmt, ap, few, &items, &whole);
    if (n < 0) return NULL;
    PyObject *result = NULL;
    if (whole) {
        PyObject *callable = PyObject_GetAttrString(target, name);
        if (callable) {
            result = PyObject_Call(callable, whole, NULL);
            Py_DECREF(callable);
        }
        Py_DECREF(whole);
        return result;
    }
    items[0] = target;
    result = _WeavePy_CallMethodNamed(name, items, (size_t)n + 1);
    weavepy_drop_args(items, n, few);
    return result;
}

PyObject *PyObject_CallMethod(PyObject *target, const char *name, const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    PyObject *result = call_method_with(target, name, fmt, &ap);
    va_end(ap);
    return result;
}

/* The arguments up to the NULL, after the `set` first ones that `few` has
 * already, in `few` if they fit there and in a block of
 * their own if not. */
static PyObject **weavepy_object_args(va_list ap, PyObject **few, Py_ssize_t set,
                                      Py_ssize_t *count) {
    PyObject **items = few;
    Py_ssize_t cap = WEAVEPY_FEW_ARGS, n = set;
    while (1) {
        PyObject *p = va_arg(ap, PyObject *);
        if (!p) break;
        if (n == cap) {
            PyObject **more = (PyObject **)malloc(2 * cap * sizeof(PyObject *));
            if (!more) break;
            memcpy(more, items, n * sizeof(PyObject *));
            if (items != few) free(items);
            items = more;
            cap *= 2;
        }
        items[n++] = p;
    }
    *count = n;
    return items;
}

PyObject *PyObject_CallMethodObjArgs(PyObject *target, PyObject *name, ...) {
    if (!target || !name) return NULL;
    PyObject *few[WEAVEPY_FEW_ARGS];
    few[0] = target;
    Py_ssize_t n;
    va_list ap;
    va_start(ap, name);
    PyObject **items = weavepy_object_args(ap, few, 1, &n);
    va_end(ap);
    PyObject *result = PyObject_VectorcallMethod(name, items, (size_t)n, NULL);
    if (items != few) free(items);
    return result;
}

PyObject *PyObject_CallFunctionObjArgs(PyObject *callable, ...) {
    if (!callable) return NULL;
    PyObject *few[WEAVEPY_FEW_ARGS];
    Py_ssize_t n;
    va_list ap;
    va_start(ap, callable);
    PyObject **items = weavepy_object_args(ap, few, 0, &n);
    va_end(ap);
    PyObject *result = PyObject_Vectorcall(callable, items, (size_t)n, NULL);
    if (items != few) free(items);
    return result;
}

/* --------------------------------------------------------------
 * RFC 0046 (wave 4): variadic tail numpy links.
 * -------------------------------------------------------------- */

/* PyOS_snprintf — a thin, locale-independent vsnprintf wrapper, matching
 * CPython's behaviour of always NUL-terminating the buffer. */
int PyOS_snprintf(char *str, size_t size, const char *format, ...) {
    va_list ap;
    va_start(ap, format);
    int n = vsnprintf(str, size, format, ap);
    va_end(ap);
    if (size > 0) {
        str[size - 1] = '\0';
    }
    return n;
}

int PyOS_vsnprintf(char *str, size_t size, const char *format, va_list va) {
    int n = vsnprintf(str, size, format, va);
    if (size > 0) {
        str[size - 1] = '\0';
    }
    return n;
}

/* PyErr_WarnFormat — format the message and route it through the
 * non-variadic PyErr_WarnEx. Warnings are advisory; a failure to render
 * the warning never aborts the caller. */
int PyErr_WarnFormat(PyObject *category, Py_ssize_t stack_level,
                     const char *format, ...) {
    char buf[1024];
    va_list ap;
    va_start(ap, format);
    vsnprintf(buf, sizeof(buf), format, ap);
    va_end(ap);
    buf[sizeof(buf) - 1] = '\0';
    return PyErr_WarnEx(category, buf, stack_level);
}

/* --------------------------------------------------------------
 * The names by which an extension calls these functions if it was
 * compiled with PY_SSIZE_T_CLEAN and the headers of Python 3.12 or
 * older. Wheels for the limited API are: psutil's, say.
 * -------------------------------------------------------------- */

int _PyArg_Parse_SizeT(PyObject *args, const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    int rc = parse_args_from(args, fmt, &ap, true);
    va_end(ap);
    return rc;
}

int _PyArg_ParseTuple_SizeT(PyObject *args, const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    int rc = PyArg_VaParse(args, fmt, ap);
    va_end(ap);
    return rc;
}

int _PyArg_VaParse_SizeT(PyObject *args, const char *fmt, va_list ap) {
    return PyArg_VaParse(args, fmt, ap);
}

int _PyArg_ParseTupleAndKeywords_SizeT(PyObject *args, PyObject *kwargs, const char *fmt,
                                       char **kwlist, ...) {
    va_list ap;
    va_start(ap, kwlist);
    int rc = parse_args_kw_from(args, kwargs, fmt, kwlist, &ap);
    va_end(ap);
    return rc;
}

int _PyArg_VaParseTupleAndKeywords_SizeT(PyObject *args, PyObject *kwargs, const char *fmt,
                                         char **kwlist, va_list ap) {
    return PyArg_VaParseTupleAndKeywords(args, kwargs, fmt, kwlist, ap);
}

PyObject *_Py_BuildValue_SizeT(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    PyObject *result = Py_VaBuildValue(fmt, ap);
    va_end(ap);
    return result;
}

PyObject *_Py_VaBuildValue_SizeT(const char *fmt, va_list ap) {
    return Py_VaBuildValue(fmt, ap);
}

PyObject *_PyObject_CallFunction_SizeT(PyObject *callable, const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    PyObject *result = call_function_with(callable, fmt, &ap);
    va_end(ap);
    return result;
}

PyObject *_PyObject_CallMethod_SizeT(PyObject *target, const char *name, const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    PyObject *result = call_method_with(target, name, fmt, &ap);
    va_end(ap);
    return result;
}
