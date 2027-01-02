/*
 * _values: values that C builds, keeps, changes, and hands back.
 *
 * `Num` is a scalar with an allocator of its own, as an array library's are;
 * `Row` is an array of them, whose comparison is another array. The functions
 * build containers through each part of the API that does so, write into them
 * after Python has seen them, and keep references that outlive the call. The
 * driver in crates/weavepy-capi/tests/capi_values.rs checks that a value is
 * the same whichever side holds it.
 *
 * Compiled against the stock CPython 3.14 headers.
 */
#define PY_SSIZE_T_CLEAN
#include <Python.h>
#include <errno.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>

/* (Its header is one of the internal ones.) */
extern PyObject *_PyList_Extend(PyListObject *, PyObject *);

#define FAST(f) ((PyCFunction)(void (*)(void))(f))

/* ---- Num ---- */

typedef struct {
    PyObject_HEAD
    double v;
} Num;

static PyTypeObject Num_Type;
static PyTypeObject Row_Type;
static PyObject *num_kind_object = NULL;
static long compared = 0;

static PyObject *
num_alloc(PyTypeObject *type, Py_ssize_t n)
{
    PyObject *o = (PyObject *)malloc(type->tp_basicsize);
    if (o == NULL) {
        return PyErr_NoMemory();
    }
    memset(o, 0, type->tp_basicsize);
    return PyObject_Init(o, type);
}

static void
num_dealloc(PyObject *o)
{
    free(o);
}

static PyObject *
num_make(double v)
{
    Num *n = (Num *)Num_Type.tp_alloc(&Num_Type, 0);
    if (n != NULL) {
        n->v = v;
    }
    return (PyObject *)n;
}

static PyObject *
num_new(PyTypeObject *type, PyObject *args, PyObject *kwargs)
{
    double v = 0.0;
    return PyArg_ParseTuple(args, "|d", &v) ? num_make(v) : NULL;
}

static int
as_double(PyObject *o, double *v)
{
    if (Py_TYPE(o) == &Num_Type) {
        *v = ((Num *)o)->v;
        return 1;
    }
    if (PyFloat_Check(o)) {
        *v = PyFloat_AS_DOUBLE(o);
        return 1;
    }
    if (PyLong_Check(o)) {
        *v = PyLong_AsDouble(o);
        return !(*v == -1.0 && PyErr_Occurred());
    }
    return 0;
}

#define NUM_BINARY(name, expr)                                                \
    static PyObject *name(PyObject *a, PyObject *b)                           \
    {                                                                         \
        double x, y;                                                          \
        if (!as_double(a, &x) || !as_double(b, &y)) {                         \
            if (PyErr_Occurred()) {                                           \
                return NULL;                                                  \
            }                                                                 \
            Py_RETURN_NOTIMPLEMENTED;                                         \
        }                                                                     \
        return num_make(expr);                                                \
    }

NUM_BINARY(num_add, x + y)
NUM_BINARY(num_sub, x - y)
NUM_BINARY(num_mul, x * y)

static PyObject *
num_div(PyObject *a, PyObject *b)
{
    double x, y;
    if (!as_double(a, &x) || !as_double(b, &y)) {
        Py_RETURN_NOTIMPLEMENTED;
    }
    if (y == 0.0) {
        PyErr_SetString(PyExc_ZeroDivisionError, "Num by zero");
        return NULL;
    }
    return num_make(x / y);
}

static PyObject *
num_float(PyObject *a)
{
    return PyFloat_FromDouble(((Num *)a)->v);
}

static PyObject *
num_int(PyObject *a)
{
    return PyLong_FromDouble(((Num *)a)->v);
}

static int
num_bool(PyObject *a)
{
    return ((Num *)a)->v != 0.0;
}

static PyObject *
num_compare(PyObject *a, PyObject *b, int op)
{
    double x, y;
    compared++;
    if (!as_double(a, &x) || !as_double(b, &y)) {
        Py_RETURN_NOTIMPLEMENTED;
    }
    if (y == 13.0) {
        PyErr_SetString(PyExc_ValueError, "unlucky");
        return NULL;
    }
    /* Ordering answers with a Num, as an array library's own bool. */
    if (op == Py_LT || op == Py_GT) {
        return num_make(op == Py_LT ? x < y : x > y);
    }
    Py_RETURN_RICHCOMPARE(x, y, op);
}

static Py_hash_t
num_hash(PyObject *a)
{
    return 1 + (Py_hash_t)((Num *)a)->v;
}

static PyObject *
num_repr(PyObject *a)
{
    char buffer[64];
    PyOS_snprintf(buffer, sizeof(buffer), "Num(%d)", (int)((Num *)a)->v);
    return PyUnicode_FromString(buffer);
}

static PyObject *
num_half(PyObject *a, void *closure)
{
    if (((Num *)a)->v < 0.0) {
        PyErr_SetString(PyExc_AttributeError, "no half");
        return NULL;
    }
    return num_make(((Num *)a)->v / 2);
}

static PyObject *
num_kind(PyObject *a, void *closure)
{
    if (((Num *)a)->v == 13.0) {
        PyErr_SetString(PyExc_ValueError, "unlucky");
        return NULL;
    }
    return Py_NewRef(num_kind_object);
}

static PyObject *
num_item(PyObject *a, PyObject *unused)
{
    return PyFloat_FromDouble(((Num *)a)->v);
}

static PyObject *
num_plus(PyObject *a, PyObject *const *args, Py_ssize_t n)
{
    double total = ((Num *)a)->v, v;
    for (Py_ssize_t i = 0; i < n; i++) {
        if (!as_double(args[i], &v)) {
            PyErr_SetString(PyExc_TypeError, "plus() of numbers");
            return NULL;
        }
        total += v;
    }
    return num_make(total);
}

static PyObject *
num_negative(PyObject *o)
{
    return num_make(-((Num *)o)->v);
}

static PyObject *
num_absolute(PyObject *o)
{
    double v = ((Num *)o)->v;
    return num_make(v < 0 ? -v : v);
}

static PyNumberMethods num_number = {
    .nb_add = num_add,
    .nb_subtract = num_sub,
    .nb_multiply = num_mul,
    .nb_true_divide = num_div,
    .nb_float = num_float,
    .nb_int = num_int,
    .nb_bool = num_bool,
    .nb_negative = num_negative,
    .nb_absolute = num_absolute,
};

static PyMethodDef num_methods[] = {
    {"item", num_item, METH_NOARGS, NULL},
    {"plus", FAST(num_plus), METH_FASTCALL, NULL},
    {NULL},
};

static PyGetSetDef num_getset[] = {
    {"half", num_half, NULL, NULL, NULL},
    {"kind", num_kind, NULL, NULL, NULL},
    {NULL},
};

static PyTypeObject Num_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "_values.Num",
    .tp_basicsize = sizeof(Num),
    .tp_flags = Py_TPFLAGS_DEFAULT,
    .tp_alloc = num_alloc,
    .tp_new = num_new,
    .tp_dealloc = num_dealloc,
    .tp_as_number = &num_number,
    .tp_richcompare = num_compare,
    .tp_hash = num_hash,
    .tp_repr = num_repr,
    .tp_methods = num_methods,
    .tp_getset = num_getset,
};

/* ---- Dial: a number whose objects the interpreter makes, with every slot of
 * one operand, any of which may be unlucky or answer with another type ---- */

typedef struct {
    PyObject_HEAD
    long v;
} Dial;

static int
dial_init(PyObject *o, PyObject *args, PyObject *kwargs)
{
    return PyArg_ParseTuple(args, "l", &((Dial *)o)->v) ? 0 : -1;
}

static PyObject *
dial_answer(PyObject *o, long v)
{
    if (((Dial *)o)->v == 13) {
        PyErr_SetString(PyExc_ValueError, "unlucky");
        return NULL;
    }
    return ((Dial *)o)->v == 14 ? PyUnicode_FromString("14") : PyLong_FromLong(v);
}

static PyObject *dial_int(PyObject *o) { return dial_answer(o, ((Dial *)o)->v); }
static PyObject *dial_index(PyObject *o) { return dial_answer(o, ((Dial *)o)->v + 100); }
static PyObject *dial_negative(PyObject *o) { return dial_answer(o, -((Dial *)o)->v); }
static PyObject *dial_positive(PyObject *o) { return dial_answer(o, ((Dial *)o)->v + 1); }
static PyObject *dial_invert(PyObject *o) { return dial_answer(o, ~((Dial *)o)->v); }
static PyObject *dial_absolute(PyObject *o) { return dial_answer(o, labs(((Dial *)o)->v)); }

static PyObject *
dial_float(PyObject *o)
{
    PyObject *r = dial_answer(o, 0);
    if (r != NULL && PyLong_Check(r)) {
        Py_DECREF(r);
        r = PyFloat_FromDouble(((Dial *)o)->v / 2.0);
    }
    return r;
}

static PyNumberMethods dial_number = {
    .nb_int = dial_int,
    .nb_index = dial_index,
    .nb_float = dial_float,
    .nb_negative = dial_negative,
    .nb_positive = dial_positive,
    .nb_invert = dial_invert,
    .nb_absolute = dial_absolute,
};

static PyTypeObject Dial_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "_values.Dial",
    .tp_basicsize = sizeof(Dial),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .tp_new = PyType_GenericNew,
    .tp_init = dial_init,
    .tp_as_number = &dial_number,
};

/* ---- Row ---- */

typedef struct {
    PyObject_HEAD
    Py_ssize_t n;
    double *data;
} Row;

static Row *
row_make(Py_ssize_t n)
{
    Row *r = (Row *)Row_Type.tp_alloc(&Row_Type, 0);
    if (r != NULL) {
        r->n = n;
        r->data = calloc(n ? n : 1, sizeof(double));
    }
    return r;
}

static PyObject *
row_new(PyTypeObject *type, PyObject *args, PyObject *kwargs)
{
    Py_ssize_t n;
    if (!PyArg_ParseTuple(args, "n", &n)) {
        return NULL;
    }
    Row *r = row_make(n);
    for (Py_ssize_t i = 0; r != NULL && i < n; i++) {
        r->data[i] = (double)i;
    }
    return (PyObject *)r;
}

static void
row_dealloc(Row *r)
{
    free(r->data);
    Py_TYPE(r)->tp_free((PyObject *)r);
}

static Py_ssize_t
row_length(Row *r)
{
    return r->n;
}

static PyObject *
row_item(Row *r, Py_ssize_t i)
{
    if (i < 0 || i >= r->n) {
        PyErr_Format(PyExc_IndexError, "index %zd of %zd", i, r->n);
        return NULL;
    }
    if (r->data[i] == 13.0) {
        PyErr_SetString(PyExc_ValueError, "unlucky");
        return NULL;
    }
    return num_make(r->data[i]);
}

static PyObject *
row_iter(PyObject *r)
{
    return PySeqIter_New(r);
}

static PyObject *
row_compare(PyObject *a, PyObject *b, int op)
{
    double y;
    if (Py_TYPE(a) != &Row_Type || !as_double(b, &y)) {
        Py_RETURN_NOTIMPLEMENTED;
    }
    Row *r = (Row *)a, *out = row_make(r->n);
    for (Py_ssize_t i = 0; out != NULL && i < r->n; i++) {
        double x = r->data[i];
        out->data[i] = op == Py_LT ? x < y : op == Py_GT ? x > y : x == y;
    }
    return (PyObject *)out;
}

static PyObject *
row_shape(PyObject *r, void *closure)
{
    return Py_BuildValue("(nO)", ((Row *)r)->n, Py_None);
}

static PySequenceMethods row_sequence = {
    .sq_length = (lenfunc)row_length,
    .sq_item = (ssizeargfunc)row_item,
};

static PyObject *
row_kind(PyObject *r, void *closure)
{
    return Py_NewRef(num_kind_object);
}

/* The first item, which an empty row doesn't have. */
static PyObject *
row_first(PyObject *r, void *closure)
{
    if (((Row *)r)->n == 0) {
        PyErr_SetString(PyExc_AttributeError, "empty");
        return NULL;
    }
    return row_item((Row *)r, 0);
}

static PyGetSetDef row_getset[] = {
    {"shape", row_shape, NULL, NULL, NULL},
    {"kind", row_kind, NULL, NULL, NULL},
    {"first", row_first, NULL, NULL, NULL},
    {NULL},
};

static PyTypeObject Row_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "_values.Row",
    .tp_basicsize = sizeof(Row),
    .tp_flags = Py_TPFLAGS_DEFAULT,
    .tp_new = row_new,
    .tp_dealloc = (destructor)row_dealloc,
    .tp_as_sequence = &row_sequence,
    .tp_richcompare = row_compare,
    .tp_iter = row_iter,
    .tp_getset = row_getset,
};

/* ---- Kind and Hook ---- */

/* What a number is made by: `type` is its type, or missing. */
typedef struct {
    PyObject_HEAD
    PyObject *type;
    int size;
} Kind;

static PyMemberDef kind_members[] = {
    {"type", Py_T_OBJECT_EX, offsetof(Kind, type), Py_READONLY, NULL},
    {"size", Py_T_INT, offsetof(Kind, size), Py_READONLY, NULL},
    {NULL},
};

static PyObject *
kind_new(PyTypeObject *type, PyObject *args, PyObject *kwargs)
{
    PyObject *of = NULL;
    if (!PyArg_ParseTuple(args, "|O", &of)) {
        return NULL;
    }
    Kind *k = (Kind *)type->tp_alloc(type, 0);
    if (k != NULL) {
        k->type = Py_XNewRef(of);
        k->size = 8;
    }
    return (PyObject *)k;
}

static void
kind_dealloc(PyObject *k)
{
    Py_XDECREF(((Kind *)k)->type);
    Py_TYPE(k)->tp_free(k);
}

static PyTypeObject Kind_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "_values.Kind",
    .tp_basicsize = sizeof(Kind),
    .tp_flags = Py_TPFLAGS_DEFAULT,
    .tp_new = kind_new,
    .tp_dealloc = kind_dealloc,
    .tp_members = kind_members,
};

/* An object whose type looks its attributes up itself. */
static long hook_reads = 0;

static PyObject *
hook_getattro(PyObject *o, PyObject *name)
{
    const char *s = PyUnicode_AsUTF8(name);
    if (s == NULL) {
        return NULL;
    }
    if (strcmp(s, "sometimes") == 0 && ++hook_reads % 2) {
        return PyLong_FromLong(hook_reads);
    }
    return PyObject_GenericGetAttr(o, name);
}

static PyTypeObject Hook_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "_values.Hook",
    .tp_basicsize = sizeof(PyObject),
    .tp_flags = Py_TPFLAGS_DEFAULT,
    .tp_new = PyType_GenericNew,
    .tp_getattro = hook_getattro,
};

/* ---- Pair ---- */

/* An object whose type both reads and stores its attributes itself: `x` and
 * `y` hold whatever is stored there, storing `call` calls the value with the
 * object, and the rest goes the generic way. A `Pair` is C's own memory, a
 * `PairOwn` what `tp_alloc` gives. */
typedef struct {
    PyObject_HEAD
    PyObject *of[2];
} Pair;

static PyObject **
pair_field(PyObject *o, PyObject *name)
{
    if (PyUnicode_GET_LENGTH(name) == 1) {
        Py_UCS4 c = PyUnicode_READ_CHAR(name, 0);
        if (c == 'x' || c == 'y') {
            return &((Pair *)o)->of[c - 'x'];
        }
    }
    return NULL;
}

static PyObject *
pair_getattro(PyObject *o, PyObject *name)
{
    PyObject **at = pair_field(o, name);
    if (at != NULL && *at != NULL) {
        return Py_NewRef(*at);
    }
    return PyObject_GenericGetAttr(o, name);
}

static int
pair_setattro(PyObject *o, PyObject *name, PyObject *value)
{
    PyObject **at = pair_field(o, name);
    if (at != NULL) {
        Py_XSETREF(*at, Py_XNewRef(value));
        return 0;
    }
    if (value != NULL && PyUnicode_EqualToUTF8(name, "call")) {
        PyObject *r = PyObject_CallOneArg(value, o);
        Py_XDECREF(r);
        return r == NULL ? -1 : 0;
    }
    return PyObject_GenericSetAttr(o, name, value);
}

static PyObject *
pair_alloc(PyTypeObject *type, Py_ssize_t n)
{
    Pair *p = PyObject_New(Pair, type);
    if (p != NULL) {
        p->of[0] = p->of[1] = NULL;
    }
    return (PyObject *)p;
}

static void
pair_dealloc(PyObject *o)
{
    Py_CLEAR(((Pair *)o)->of[0]);
    Py_CLEAR(((Pair *)o)->of[1]);
    Py_TYPE(o)->tp_free(o);
}

static PyTypeObject Pair_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "_values.Pair",
    .tp_basicsize = sizeof(Pair),
    .tp_flags = Py_TPFLAGS_DEFAULT,
    .tp_new = PyType_GenericNew,
    .tp_alloc = pair_alloc,
    .tp_free = PyObject_Free,
    .tp_dealloc = pair_dealloc,
    .tp_getattro = pair_getattro,
    .tp_setattro = pair_setattro,
};

static PyTypeObject PairOwn_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "_values.PairOwn",
    .tp_basicsize = sizeof(Pair),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .tp_new = PyType_GenericNew,
    .tp_dealloc = pair_dealloc,
    .tp_getattro = pair_getattro,
    .tp_setattro = pair_setattro,
};

/* ---- Link ---- */

/* An object that owns another, which goes before its own memory does or
   after, by whether `first` is set. */
typedef struct {
    PyObject_HEAD
    PyObject *next;
    int first;
    int tag;
} Link;

static PyObject *
link_alloc(PyTypeObject *type, Py_ssize_t n)
{
    PyObject *o = PyObject_Malloc(type->tp_basicsize);
    if (o == NULL) {
        return PyErr_NoMemory();
    }
    memset(o, 0, type->tp_basicsize);
    return PyObject_Init(o, type);
}

static PyObject *
link_new(PyTypeObject *type, PyObject *args, PyObject *kwargs)
{
    PyObject *next;
    int first, tag;
    if (!PyArg_ParseTuple(args, "Oii", &next, &first, &tag)) {
        return NULL;
    }
    Link *l = (Link *)type->tp_alloc(type, 0);
    if (l != NULL) {
        l->next = Py_NewRef(next);
        l->first = first;
        l->tag = tag;
    }
    return (PyObject *)l;
}

static void
link_dealloc(Link *l)
{
    PyObject *next = l->next;
    if (l->first) {
        Py_DECREF(next);
        Py_TYPE(l)->tp_free((PyObject *)l);
    } else {
        Py_TYPE(l)->tp_free((PyObject *)l);
        Py_DECREF(next);
    }
}

static PyObject *
link_tags(Link *l, PyObject *unused)
{
    PyObject *tags = PyList_New(0);
    while (tags != NULL) {
        PyObject *tag = PyLong_FromLong(l->tag);
        if (PyList_Append(tags, tag) < 0) {
            Py_CLEAR(tags);
        }
        Py_DECREF(tag);
        if (Py_TYPE(l->next) != Py_TYPE(l)) {
            break;
        }
        l = (Link *)l->next;
    }
    return tags;
}

static PyMethodDef link_methods[] = {
    {"tags", (PyCFunction)link_tags, METH_NOARGS, NULL},
    {NULL},
};

static PyTypeObject Link_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "_values.Link",
    .tp_basicsize = sizeof(Link),
    .tp_flags = Py_TPFLAGS_DEFAULT,
    .tp_new = link_new,
    .tp_alloc = link_alloc,
    .tp_dealloc = (destructor)link_dealloc,
    .tp_free = PyObject_Free,
    .tp_methods = link_methods,
};

/* ---- Opts ---- */

/* Opts(first, second=None, *, scale=1.0, keep=0): `keep` is 1 to keep the
 * dictionary of the keywords, and 2 to write in it. */
typedef struct {
    PyObject_HEAD
    PyObject *first, *second, *kept;
    double scale;
} Opts;

static int
opts_init(Opts *o, PyObject *args, PyObject *kwargs)
{
    static char *names[] = {"first", "second", "scale", "keep", NULL};
    PyObject *first, *second = Py_None;
    double scale = 1.0;
    int keep = 0;
    if (!PyArg_ParseTupleAndKeywords(args, kwargs, "O|O$di:Opts", names,
                                     &first, &second, &scale, &keep)) {
        return -1;
    }
    if (keep == 2 && PyDict_SetItemString(kwargs, "more", first) < 0) {
        return -1;
    }
    Py_XSETREF(o->first, Py_NewRef(first));
    Py_XSETREF(o->second, Py_NewRef(second));
    Py_XSETREF(o->kept, keep == 1 ? Py_NewRef(kwargs) : NULL);
    o->scale = scale;
    return 0;
}

static void
opts_dealloc(Opts *o)
{
    Py_XDECREF(o->first);
    Py_XDECREF(o->second);
    Py_XDECREF(o->kept);
    Py_TYPE(o)->tp_free((PyObject *)o);
}

static PyObject *
opts_parts(Opts *o, PyObject *unused)
{
    return Py_BuildValue("(OOdO)", o->first, o->second, o->scale,
                         o->kept == NULL ? Py_None : o->kept);
}

static PyMethodDef opts_methods[] = {
    {"parts", (PyCFunction)opts_parts, METH_NOARGS, NULL},
    {NULL},
};

static PyTypeObject Opts_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "_values.Opts",
    .tp_basicsize = sizeof(Opts),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .tp_new = PyType_GenericNew,
    .tp_init = (initproc)opts_init,
    .tp_dealloc = (destructor)opts_dealloc,
    .tp_methods = opts_methods,
};

/* ---- Types that Python subclasses ---- */

typedef struct {
    PyObject_HEAD
    int n;
} Base;

static PyMemberDef base_members[] = {
    {"n", Py_T_INT, offsetof(Base, n), 0, NULL},
    {NULL},
};

static PyObject *
base_double(PyObject *self, PyObject *unused)
{
    return PyLong_FromLong(2L * ((Base *)self)->n);
}

/* Base.of(n) and Base.half(n): of the class, and of nothing. */
static PyObject *
base_of(PyObject *cls, PyObject *n)
{
    PyObject *o = PyObject_CallNoArgs(cls);
    if (o != NULL) {
        ((Base *)o)->n = (int)PyLong_AsLong(n);
    }
    return o;
}

static PyObject *
base_half(PyObject *unused, PyObject *n)
{
    return PyLong_FromLong(PyLong_AsLong(n) / 2);
}

static PyMethodDef base_methods[] = {
    {"double", base_double, METH_NOARGS, NULL},
    {"__twice__", base_double, METH_NOARGS, "__twice__($self, /)\n--\n\nTwice the number."},
    {"of", base_of, METH_O | METH_CLASS, "of(n)\n\nOne with a number."},
    {"half", base_half, METH_O | METH_STATIC, "Half of a number."},
    {NULL},
};

static PyTypeObject Base_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "_values.Base",
    .tp_basicsize = sizeof(Base),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .tp_new = PyType_GenericNew,
    .tp_members = base_members,
    .tp_methods = base_methods,
};

/* A class with a metaclass of the extension's own, as NumPy's DTypes are:
 * Made(cls) is an instance of `cls`, and Made() one of MadeSub. */
static PyTypeObject Meta_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "_values.Meta",
    .tp_basicsize = sizeof(PyHeapTypeObject),
    .tp_flags = Py_TPFLAGS_DEFAULT,
};

static PyTypeObject MadeSub_Type;

static PyObject *
made_new(PyTypeObject *type, PyObject *args, PyObject *kwargs)
{
    PyObject *as = NULL;
    if (!PyArg_ParseTuple(args, "|O", &as)) {
        return NULL;
    }
    PyTypeObject *t = as != NULL ? (PyTypeObject *)as : &MadeSub_Type;
    return t->tp_alloc(t, 0);
}

static PyTypeObject Made_Type = {
    PyVarObject_HEAD_INIT(&Meta_Type, 0)
    .tp_name = "_values.Made",
    .tp_basicsize = sizeof(PyObject),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .tp_new = made_new,
};

static PyTypeObject MadeSub_Type = {
    PyVarObject_HEAD_INIT(&Meta_Type, 0)
    .tp_name = "_values.MadeSub",
    .tp_basicsize = sizeof(PyObject),
    .tp_flags = Py_TPFLAGS_DEFAULT,
    .tp_base = &Made_Type,
    .tp_new = made_new,
};

/* One made from a spec, with nothing in its instances. */
static PyObject *
bare_len(PyObject *self, PyObject *unused)
{
    return PyLong_FromLong(3);
}

static PyMethodDef bare_methods[] = {
    {"three", bare_len, METH_NOARGS, NULL},
    {NULL},
};

static PyType_Slot bare_slots[] = {
    {Py_tp_methods, bare_methods},
    {0, NULL},
};

static PyType_Spec bare_spec = {
    .name = "_values.Bare",
    .basicsize = sizeof(PyObject),
    .flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .slots = bare_slots,
};

/* ---- Functions of a type of their own, as Cython makes them ---- */

/* Func(name): called, the name, the arguments, and the keywords, by the
 * vectorcall function that the instance has; read through an object, bound to
 * it. A call that is given `fail` raises what it was given. */
typedef struct {
    PyObject_HEAD
    vectorcallfunc vectorcall;
    PyObject *name;
} Func;

static PyObject *
func_vectorcall(PyObject *self, PyObject *const *args, size_t nargsf, PyObject *kwnames)
{
    Py_ssize_t n = PyVectorcall_NARGS(nargsf);
    Py_ssize_t nk = kwnames == NULL ? 0 : PyTuple_GET_SIZE(kwnames);
    PyObject *given = PyTuple_New(n), *named = PyDict_New();
    if (given == NULL || named == NULL) {
        goto failed;
    }
    for (Py_ssize_t i = 0; i < n; i++) {
        PyTuple_SET_ITEM(given, i, Py_NewRef(args[i]));
    }
    for (Py_ssize_t i = 0; i < nk; i++) {
        PyObject *name = PyTuple_GET_ITEM(kwnames, i);
        if (PyUnicode_EqualToUTF8(name, "fail")) {
            PyErr_SetObject(PyExc_ValueError, args[n + i]);
            goto failed;
        }
        if (PyDict_SetItem(named, name, args[n + i]) < 0) {
            goto failed;
        }
    }
    return Py_BuildValue("(ONN)", ((Func *)self)->name, given, named);
failed:
    Py_XDECREF(given);
    Py_XDECREF(named);
    return NULL;
}

static PyObject *
func_new(PyTypeObject *type, PyObject *args, PyObject *kwds)
{
    PyObject *name;
    if (!PyArg_ParseTuple(args, "O", &name)) {
        return NULL;
    }
    Func *f = (Func *)type->tp_alloc(type, 0);
    if (f != NULL) {
        f->vectorcall = func_vectorcall;
        f->name = Py_NewRef(name);
    }
    return (PyObject *)f;
}

static void
func_dealloc(PyObject *self)
{
    PyTypeObject *type = Py_TYPE(self);
    Py_XDECREF(((Func *)self)->name);
    type->tp_free(self);
    Py_DECREF(type);
}

static PyObject *
func_descr_get(PyObject *self, PyObject *obj, PyObject *type)
{
    return obj == NULL ? Py_NewRef(self) : PyMethod_New(self, obj);
}

static PyMemberDef func_members[] = {
    {"__vectorcalloffset__", Py_T_PYSSIZET, offsetof(Func, vectorcall), Py_READONLY, NULL},
    {"name", Py_T_OBJECT_EX, offsetof(Func, name), Py_READONLY, NULL},
    {NULL},
};

static PyType_Slot func_slots[] = {
    {Py_tp_new, (void *)func_new},
    {Py_tp_dealloc, (void *)func_dealloc},
    {Py_tp_call, (void *)PyVectorcall_Call},
    {Py_tp_descr_get, (void *)func_descr_get},
    {Py_tp_members, func_members},
    {0, NULL},
};

static PyType_Spec func_spec = {
    .name = "_values.Func",
    .basicsize = sizeof(Func),
    .flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_METHOD_DESCRIPTOR | Py_TPFLAGS_HAVE_VECTORCALL,
    .slots = func_slots,
};

/* A type whose methods are such functions, put there by `host`, beside two
 * of the usual kind that take keywords. */
static PyObject *
host_named(PyObject *self, PyObject *const *args, Py_ssize_t n, PyObject *kwnames)
{
    PyObject *of = PyLong_FromLong(7);
    if (of == NULL) {
        return NULL;
    }
    Func f = {.name = of};
    PyObject *r = func_vectorcall((PyObject *)&f, args, n, kwnames);
    Py_DECREF(of);
    return r;
}

static PyObject *
host_packed(PyObject *self, PyObject *args, PyObject *kwds)
{
    return Py_BuildValue("(OO)", args, kwds == NULL ? Py_None : kwds);
}

static PyMethodDef host_methods[] = {
    {"named", (PyCFunction)(void (*)(void))host_named, METH_FASTCALL | METH_KEYWORDS, NULL},
    {"packed", (PyCFunction)(void (*)(void))host_packed, METH_VARARGS | METH_KEYWORDS, NULL},
    {NULL},
};

static PyTypeObject Host_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "_values.Host",
    .tp_basicsize = sizeof(PyObject),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .tp_methods = host_methods,
    .tp_new = PyType_GenericNew,
};

/* host(name, f): `f` is Host's `name` from here on. */
static PyObject *
values_host(PyObject *m, PyObject *const *a, Py_ssize_t n)
{
    PyObject *dict = PyType_GetDict(&Host_Type);
    int r = dict == NULL ? -1 : PyDict_SetItem(dict, a[0], a[1]);
    Py_XDECREF(dict);
    if (r < 0) {
        return NULL;
    }
    PyType_Modified(&Host_Type);
    Py_RETURN_NONE;
}

/* special(o, name): what `o`'s class has under `name`, bound to `o`: how C
 * finds `__enter__`. */
static PyObject *
values_special(PyObject *m, PyObject *const *a, Py_ssize_t n)
{
    PyTypeObject *type = Py_TYPE(a[0]);
    PyObject *found = _PyType_Lookup(type, a[1]);
    if (found == NULL) {
        return PyUnicode_FromString("nothing");
    }
    descrgetfunc get = Py_TYPE(found)->tp_descr_get;
    return get == NULL ? Py_NewRef(found) : get(found, a[0], (PyObject *)type);
}

/* with_dict(f, args, kwds): by PyObject_VectorcallDict. */
static PyObject *
values_with_dict(PyObject *m, PyObject *const *a, Py_ssize_t n)
{
    return PyObject_VectorcallDict(a[0], &PyTuple_GET_ITEM(a[1], 0), PyTuple_GET_SIZE(a[1]),
                                   n > 2 ? a[2] : NULL);
}

/* ---- Containers ---- */

static PyObject *
values_compared(PyObject *m, PyObject *unused)
{
    return PyLong_FromLong(compared);
}

/* The arguments' own tuple, kept past the call or handed back. */
static PyObject *kept = NULL;

static PyObject *
values_keep(PyObject *m, PyObject *args)
{
    Py_XSETREF(kept, Py_NewRef(args));
    Py_RETURN_NONE;
}

static PyObject *
values_same(PyObject *m, PyObject *args)
{
    return Py_NewRef(args);
}

static PyObject *
values_take(PyObject *m, PyObject *unused)
{
    PyObject *o = kept;
    kept = NULL;
    return o == NULL ? Py_NewRef(Py_None) : o;
}

/* ((a, b), (a,), a) by three ways to make a tuple. */
static PyObject *
values_nested(PyObject *m, PyObject *const *args, Py_ssize_t n)
{
    PyObject *one = PyTuple_New(1);
    if (one == NULL) {
        return NULL;
    }
    PyTuple_SET_ITEM(one, 0, Py_NewRef(args[0]));
    PyObject *two = PyTuple_Pack(2, args[0], args[1]);
    return two == NULL ? NULL : Py_BuildValue("NNO", two, one, args[0]);
}

/* A list of 0..n, by appends, by the macro, and by inserts at the front. */
static PyObject *
values_list(PyObject *m, PyObject *args)
{
    Py_ssize_t n;
    int how;
    if (!PyArg_ParseTuple(args, "ni", &n, &how)) {
        return NULL;
    }
    PyObject *list = PyList_New(how == 1 ? n : 0);
    for (Py_ssize_t i = 0; list != NULL && i < n; i++) {
        PyObject *v = PyLong_FromSsize_t(how == 2 ? n - 1 - i : i);
        if (how == 1) {
            PyList_SET_ITEM(list, i, v);
            continue;
        }
        if ((how == 2 ? PyList_Insert(list, 0, v) : PyList_Append(list, v)) < 0) {
            Py_CLEAR(list);
        }
        Py_DECREF(v);
    }
    return list;
}

/* A new list, seen by `f` between the writes to it. */
static PyObject *
values_shown(PyObject *m, PyObject *f)
{
    PyObject *list = PyList_New(0);
    for (long i = 0; list != NULL && i < 4; i++) {
        PyObject *v = PyLong_FromLong(1000 + i);
        int bad = PyList_Append(list, v) < 0;
        Py_DECREF(v);
        PyObject *r = bad ? NULL : PyObject_CallFunctionObjArgs(f, list, NULL);
        if (r == NULL) {
            Py_CLEAR(list);
        }
        Py_XDECREF(r);
    }
    if (list != NULL && PyList_SetItem(list, 0, PyUnicode_FromString("first")) < 0) {
        Py_CLEAR(list);
    }
    return list;
}

static PyObject *
values_itself(PyObject *m, PyObject *unused)
{
    PyObject *list = PyList_New(0);
    if (list != NULL && PyList_Append(list, list) < 0) {
        Py_CLEAR(list);
    }
    return list;
}

static PyObject *growing = NULL;

static PyObject *
values_start(PyObject *m, PyObject *unused)
{
    Py_XSETREF(growing, PyList_New(0));
    return Py_XNewRef(growing);
}

static PyObject *
values_grow(PyObject *m, PyObject *o)
{
    if (PyList_Append(growing, o) < 0) {
        return NULL;
    }
    return PyLong_FromSsize_t(PyList_GET_SIZE(growing));
}

/* The list that `start` made, read and written as the macros do. */
static PyObject *
values_peek(PyObject *m, PyObject *unused)
{
    Py_ssize_t n = PyList_GET_SIZE(growing);
    PyObject *t = PyTuple_New(n);
    for (Py_ssize_t i = 0; t != NULL && i < n; i++) {
        PyTuple_SET_ITEM(t, i, Py_NewRef(PyList_GET_ITEM(growing, i)));
    }
    return t;
}

static PyObject *
values_poke(PyObject *m, PyObject *args)
{
    Py_ssize_t i;
    PyObject *o;
    if (!PyArg_ParseTuple(args, "nO", &i, &o)) {
        return NULL;
    }
    PyObject *old = PyList_GET_ITEM(growing, i);
    PyList_SET_ITEM(growing, i, Py_NewRef(o));
    Py_DECREF(old);
    Py_RETURN_NONE;
}

static PyObject *
values_frozen(PyObject *m, PyObject *items)
{
    PyObject *set = PyFrozenSet_New(NULL), *it = PyObject_GetIter(items), *v;
    while (it != NULL && set != NULL && (v = PyIter_Next(it)) != NULL) {
        if (PySet_Add(set, v) < 0) {
            Py_CLEAR(set);
        }
        Py_DECREF(v);
    }
    Py_XDECREF(it);
    return set;
}

/* Text or bytes with `part` added `n` times. */
static PyObject *
values_text(PyObject *m, PyObject *args)
{
    PyObject *start, *part;
    Py_ssize_t n;
    if (!PyArg_ParseTuple(args, "OOn", &start, &part, &n)) {
        return NULL;
    }
    PyObject *s = Py_NewRef(start);
    for (Py_ssize_t i = 0; i < n && s != NULL; i++) {
        if (PyUnicode_Check(start)) {
            PyUnicode_Append(&s, part);
        } else {
            PyBytes_Concat(&s, part);
        }
    }
    return s;
}

/* Delete the even keys, then the sum of what a walk finds. */
static PyObject *
values_odd(PyObject *m, PyObject *dict)
{
    Py_ssize_t n = PyDict_Size(dict), pos = 0;
    for (Py_ssize_t i = 0; i < n; i += 2) {
        PyObject *k = PyLong_FromSsize_t(i);
        int bad = PyDict_DelItem(dict, k) < 0;
        Py_DECREF(k);
        if (bad) {
            return NULL;
        }
    }
    PyObject *key, *value;
    Py_ssize_t total = 0, seen = 0;
    while (PyDict_Next(dict, &pos, &key, &value)) {
        total += PyLong_AsSsize_t(key);
        seen++;
    }
    return Py_BuildValue("nn", seen, total);
}

/* ---- Calls ---- */

static PyObject *
values_many(PyObject *m, PyObject *const *a, Py_ssize_t n)
{
    PyObject *f = a[0], *o = a[1];
    PyObject *few = PyObject_CallFunctionObjArgs(f, o, NULL);
    PyObject *many = PyObject_CallFunctionObjArgs(f, o, o, o, o, o, o, o, o, o, o, o, o, o,
                                                  o, o, o, o, o, o, NULL);
    PyObject *none = PyObject_CallNoArgs(f);
    return Py_BuildValue("NNN", few, many, none);
}

static PyObject *
values_method(PyObject *m, PyObject *const *a, Py_ssize_t n)
{
    return PyObject_CallMethodObjArgs(a[0], a[1], n > 2 ? a[2] : NULL, NULL);
}

static PyObject *
values_context(PyObject *m, PyObject *const *a, Py_ssize_t n)
{
    PyObject *v = NULL;
    if (PyContextVar_Get(a[0], n > 1 ? a[1] : NULL, &v) < 0) {
        return NULL;
    }
    return v == NULL ? PyUnicode_FromString("nothing") : v;
}

/* message(error, n, size, text): `error` raised with a text of the commonest
 * directives, some of them with a width or a precision. */
static PyObject *
values_message(PyObject *m, PyObject *args)
{
    PyObject *error;
    int n;
    Py_ssize_t size;
    const char *text;
    if (!PyArg_ParseTuple(args, "Oins", &error, &n, &size, &text)) {
        return NULL;
    }
    return PyErr_Format(error, "%s|%d|%i|%u|%zd|%zu|%ld|%lu|%lld|%5d|%.2s|%%|%x|%c.", text,
                        n, n, (unsigned int)n, size, (size_t)size, (long)size,
                        (unsigned long)size, (long long)size, n, text, 255, 'z');
}

/* named(*args, **kwargs) and quick(*args, **kwargs): what each convention
 * for keywords hands the function. */
static PyObject *
values_named(PyObject *m, PyObject *args, PyObject *kwargs)
{
    return PyTuple_Pack(2, args, kwargs == NULL ? Py_None : kwargs);
}

static PyObject *
values_quick(PyObject *m, PyObject *const *a, Py_ssize_t n, PyObject *names)
{
    Py_ssize_t count = names == NULL ? 0 : PyTuple_GET_SIZE(names);
    PyObject *args = PyTuple_New(n), *kwargs = PyDict_New();
    if (args == NULL || kwargs == NULL) {
        goto fail;
    }
    for (Py_ssize_t i = 0; i < n; i++) {
        PyTuple_SET_ITEM(args, i, Py_NewRef(a[i]));
    }
    for (Py_ssize_t i = 0; i < count; i++) {
        if (PyDict_SetItem(kwargs, PyTuple_GET_ITEM(names, i), a[n + i]) < 0) {
            goto fail;
        }
    }
    return Py_BuildValue("(NN)", args, kwargs);
fail:
    Py_XDECREF(args);
    Py_XDECREF(kwargs);
    return NULL;
}

/* A callable with a vectorcall of its own, reached through `tp_call` as
 * `PyVectorcall_Call`: calls `first` with the arguments where it has one and
 * looks for the attribute `hook` on each item of its answer, then answers
 * `then`'s call with the same arguments. */
typedef struct {
    PyObject_HEAD
    vectorcallfunc vectorcall;
    PyObject *first, *then;
} Caller;

static PyObject *
caller_vectorcall(PyObject *self, PyObject *const *args, size_t nargsf, PyObject *names)
{
    Caller *c = (Caller *)self;
    if (c->first != Py_None) {
        PyObject *answer = PyObject_Vectorcall(c->first, args, nargsf, names);
        if (answer == NULL) {
            return NULL;
        }
        PyObject *items = PySequence_Fast(answer, "no sequence");
        Py_DECREF(answer);
        if (items == NULL) {
            return NULL;
        }
        PyObject *hook = PyUnicode_InternFromString("hook");
        for (Py_ssize_t i = 0; i < PySequence_Fast_GET_SIZE(items); i++) {
            PyObject *found;
            int r = PyObject_GetOptionalAttr(PySequence_Fast_GET_ITEM(items, i), hook, &found);
            if (r != 0) {
                Py_DECREF(hook);
                Py_DECREF(items);
                return r < 0 ? NULL : found;
            }
        }
        Py_DECREF(hook);
        Py_DECREF(items);
    }
    return PyObject_Vectorcall(c->then, args, nargsf, names);
}

static PyObject *
caller_make(PyTypeObject *type, PyObject *args, PyObject *kwargs)
{
    PyObject *first, *then;
    if (!PyArg_ParseTuple(args, "OO", &first, &then)) {
        return NULL;
    }
    Caller *c = (Caller *)type->tp_alloc(type, 0);
    if (c != NULL) {
        c->vectorcall = caller_vectorcall;
        c->first = Py_NewRef(first);
        c->then = Py_NewRef(then);
    }
    return (PyObject *)c;
}

static void
caller_dealloc(PyObject *o)
{
    Py_XDECREF(((Caller *)o)->first);
    Py_XDECREF(((Caller *)o)->then);
    Py_TYPE(o)->tp_free(o);
}

static PyTypeObject Caller_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "_values.Caller",
    .tp_basicsize = sizeof(Caller),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_HAVE_VECTORCALL,
    .tp_new = caller_make,
    .tp_dealloc = caller_dealloc,
    .tp_call = PyVectorcall_Call,
    .tp_vectorcall_offset = offsetof(Caller, vectorcall),
};

/* `f(*args, **kwargs)`, by a vectorcall. */
static PyObject *
values_call(PyObject *m, PyObject *const *a, Py_ssize_t n, PyObject *names)
{
    if (n < 1) {
        PyErr_SetString(PyExc_TypeError, "a callable");
        return NULL;
    }
    return PyObject_Vectorcall(a[0], a + 1, n - 1, names);
}

/* `f(*args)`, `args` dropped by C right after the call, and `f(*args)`
 * again with the first answer: `(first, second)`. */
static PyObject *
values_twice(PyObject *m, PyObject *const *a, Py_ssize_t n)
{
    PyObject *one = PyObject_Vectorcall(a[0], a + 1, n - 1, NULL);
    if (one == NULL) {
        return NULL;
    }
    PyObject *two = PyObject_CallOneArg(a[0], one);
    if (two == NULL) {
        Py_DECREF(one);
        return NULL;
    }
    return Py_BuildValue("(NN)", one, two);
}

/* Whether the object has the attribute, by each function that says so. One
 * that raises answers the exception's type, which it leaves unset. */
static PyObject *
probe_answer(int r, PyObject *found)
{
    if (r < 0) {
        PyObject *e = PyErr_GetRaisedException();
        PyObject *t = Py_NewRef((PyObject *)Py_TYPE(e));
        Py_DECREF(e);
        return t;
    }
    if (found != NULL) {
        return Py_BuildValue("(iN)", r, found);
    }
    return PyLong_FromLong(r);
}

static PyObject *
values_probe(PyObject *m, PyObject *const *a, Py_ssize_t n)
{
    const char *name = PyUnicode_AsUTF8(a[1]);
    if (name == NULL) {
        return NULL;
    }
    PyObject *out = PyList_New(4);
    PyObject *found = NULL;
    int r = PyObject_HasAttrWithError(a[0], a[1]);
    PyList_SET_ITEM(out, 0, probe_answer(r, NULL));
    r = PyObject_HasAttrStringWithError(a[0], name);
    PyList_SET_ITEM(out, 1, probe_answer(r, NULL));
    r = PyObject_GetOptionalAttr(a[0], a[1], &found);
    PyList_SET_ITEM(out, 2, probe_answer(r, found));
    found = NULL;
    r = PyObject_GetOptionalAttrString(a[0], name, &found);
    PyList_SET_ITEM(out, 3, probe_answer(r, found));
    return out;
}

/* Whether the mapping has the key, likewise. */
static PyObject *
values_haskey(PyObject *m, PyObject *const *a, Py_ssize_t n)
{
    const char *name = PyUnicode_AsUTF8(a[1]);
    if (name == NULL) {
        return NULL;
    }
    PyObject *out = PyList_New(2);
    PyList_SET_ITEM(out, 0, probe_answer(PyMapping_HasKeyWithError(a[0], a[1]), NULL));
    PyList_SET_ITEM(out, 1, probe_answer(PyMapping_HasKeyStringWithError(a[0], name), NULL));
    return out;
}

/* The object's truth as C asks for it. */
static PyObject *
values_truth(PyObject *m, PyObject *o)
{
    int r = PyObject_IsTrue(o);
    return r < 0 ? NULL : PyLong_FromLong(r);
}

/* `[f(x) for x in seq]`, `seq` read as the macros of `PySequence_Fast` read
 * it: a list that `f` changes is seen changed. */
static PyObject *
values_follow(PyObject *m, PyObject *const *a, Py_ssize_t n)
{
    PyObject *seq = PySequence_Fast(a[0], "a sequence");
    PyObject *out = seq == NULL ? NULL : PyList_New(0);
    for (Py_ssize_t i = 0; out != NULL && i < PySequence_Fast_GET_SIZE(seq); i++) {
        PyObject *x = Py_NewRef(PySequence_Fast_GET_ITEM(seq, i));
        PyObject *y = PyObject_CallOneArg(a[1], x);
        Py_DECREF(x);
        if (y == NULL || PyList_Append(out, y) < 0) {
            Py_CLEAR(out);
        }
        Py_XDECREF(y);
    }
    Py_XDECREF(seq);
    return out;
}

/* Keep the list for `peek`, `poke`, and `grow`. */
static PyObject *
values_hold(PyObject *m, PyObject *list)
{
    PyObject *seq = PySequence_Fast(list, "a sequence");
    if (seq == NULL) {
        return NULL;
    }
    Py_XSETREF(growing, seq);
    return PyLong_FromSsize_t(PySequence_Fast_GET_SIZE(seq));
}

/* parsed(first, second=None, size=0.5, *, last=None): `first` is called with
 * `second` if it can be, before the others are looked at. */
static PyObject *
values_parsed(PyObject *m, PyObject *args, PyObject *kwargs)
{
    static char *names[] = {"first", "second", "size", "last", NULL};
    PyObject *first, *second = Py_None, *last = Py_None;
    double size = 0.5;
    if (!PyArg_ParseTupleAndKeywords(args, kwargs, "O|Od$O:parsed", names,
                                     &first, &second, &size, &last)) {
        return NULL;
    }
    PyObject *got = PyCallable_Check(first) ? PyObject_CallOneArg(first, second)
                                            : Py_NewRef(first);
    return got == NULL ? NULL : Py_BuildValue("(NOdO)", got, second, size, last);
}

/* plain(a, b=0), whose format gives it no name. */
static PyObject *
values_plain(PyObject *m, PyObject *args, PyObject *kwargs)
{
    static char *names[] = {"a", "b", NULL};
    int a, b = 0;
    if (!PyArg_ParseTupleAndKeywords(args, kwargs, "i|i", names, &a, &b)) {
        return NULL;
    }
    return Py_BuildValue("(ii)", a, b);
}

/* ---- Echo ---- */

/* A mapping that answers a key with the key itself, and keeps the last key
 * and value stored in it: `last`. */
typedef struct {
    PyObject_HEAD
    PyObject *key;
    PyObject *value;
} Echo;

static PyObject *
echo_item(PyObject *e, PyObject *key)
{
    return Py_NewRef(key);
}

static int
echo_store(PyObject *e, PyObject *key, PyObject *value)
{
    if (value != NULL && PyLong_Check(value) && PyLong_AsLong(value) == 13) {
        PyErr_SetString(PyExc_ValueError, "unlucky");
        return -1;
    }
    Py_XSETREF(((Echo *)e)->key, Py_NewRef(key));
    Py_XSETREF(((Echo *)e)->value, Py_NewRef(value == NULL ? Py_Ellipsis : value));
    return 0;
}

static PyObject *
echo_last(PyObject *e, void *closure)
{
    PyObject *k = ((Echo *)e)->key, *v = ((Echo *)e)->value;
    return k == NULL ? Py_NewRef(Py_None) : PyTuple_Pack(2, k, v);
}

static void
echo_dealloc(PyObject *e)
{
    Py_XDECREF(((Echo *)e)->key);
    Py_XDECREF(((Echo *)e)->value);
    Py_TYPE(e)->tp_free(e);
}

static PyMappingMethods echo_mapping = {
    .mp_subscript = echo_item,
    .mp_ass_subscript = echo_store,
};

static PyGetSetDef echo_getset[] = {
    {"last", echo_last, NULL, NULL, NULL},
    {NULL},
};

static PyTypeObject Echo_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "_values.Echo",
    .tp_basicsize = sizeof(Echo),
    .tp_flags = Py_TPFLAGS_DEFAULT,
    .tp_new = PyType_GenericNew,
    .tp_dealloc = echo_dealloc,
    .tp_as_mapping = &echo_mapping,
    .tp_getset = echo_getset,
};

/* ---- Open ---- */

/* Memory of the type's own, with a dictionary in it and an attribute that is
 * set by a function, as protobuf's messages and cffi's structs have. */
typedef struct {
    PyObject_HEAD
    PyObject *dict;
    long width;
} Open;

static PyObject *
open_alloc(PyTypeObject *type, Py_ssize_t n)
{
    PyObject *o = (PyObject *)calloc(1, type->tp_basicsize);
    return o == NULL ? PyErr_NoMemory() : PyObject_Init(o, type);
}

static void
open_dealloc(PyObject *o)
{
    PyTypeObject *t = Py_TYPE(o);
    Py_XDECREF(((Open *)o)->dict);
    free(o);
    if (t->tp_flags & Py_TPFLAGS_HEAPTYPE) {
        Py_DECREF(t);
    }
}

static PyObject *
open_width(PyObject *o, void *unused)
{
    return PyLong_FromLong(((Open *)o)->width);
}

static int
open_set_width(PyObject *o, PyObject *v, void *unused)
{
    if (v == NULL) {
        PyErr_SetString(PyExc_AttributeError, "a width stays");
        return -1;
    }
    long w = PyLong_AsLong(v);
    if (w == -1 && PyErr_Occurred()) {
        return -1;
    }
    ((Open *)o)->width = w;
    return 0;
}

static PyGetSetDef open_getset[] = {
    {"width", open_width, open_set_width, NULL, NULL},
    {"fixed", open_width, NULL, NULL, NULL},
    {"__dict__", PyObject_GenericGetDict, PyObject_GenericSetDict, NULL, NULL},
    {NULL},
};

static PyTypeObject Open_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "_values.Open",
    .tp_basicsize = sizeof(Open),
    .tp_dictoffset = offsetof(Open, dict),
    .tp_flags = Py_TPFLAGS_DEFAULT,
    .tp_new = PyType_GenericNew,
    .tp_alloc = open_alloc,
    .tp_dealloc = open_dealloc,
    .tp_getattro = PyObject_GenericGetAttr,
    .tp_setattro = PyObject_GenericSetAttr,
    .tp_getset = open_getset,
};

/* One that Python classes derive from. */
typedef struct {
    PyObject_HEAD
    long width;
} Wide;

static PyObject *
wide_width(PyObject *o, void *unused)
{
    return PyLong_FromLong(((Wide *)o)->width);
}

static int
wide_set_width(PyObject *o, PyObject *v, void *unused)
{
    long w = v == NULL ? 0 : PyLong_AsLong(v);
    if (w == -1 && PyErr_Occurred()) {
        return -1;
    }
    ((Wide *)o)->width = w;
    return 0;
}

static PyGetSetDef wide_getset[] = {
    {"width", wide_width, wide_set_width, NULL, NULL},
    {"fixed", wide_width, NULL, NULL, NULL},
    {NULL},
};

static PyTypeObject Wide_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "_values.Wide",
    .tp_basicsize = sizeof(Wide),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .tp_new = PyType_GenericNew,
    .tp_getset = wide_getset,
};

/* `f(*args)`; a tuple that C has the only reference to gets 'mine' for its
 * first item. */
static PyObject *
values_own(PyObject *m, PyObject *const *a, Py_ssize_t n)
{
    PyObject *t = PyObject_Vectorcall(a[0], a + 1, n - 1, NULL);
    if (t != NULL && PyTuple_CheckExact(t) && PyTuple_GET_SIZE(t) > 0 && Py_REFCNT(t) == 1) {
        if (PyTuple_SetItem(t, 0, PyUnicode_FromString("mine")) < 0) {
            Py_DECREF(t);
            return NULL;
        }
    }
    return t;
}

/* api(name, ...): one C API function on the arguments, as an extension would
 * use it. */
/* `n` lists that C keeps, of the numbers from 0 to `size`, which it reads by
 * macros after each `f(lists, turn)`, turn by turn until that gives None,
 * having written the turn's number at the start of the last of them: what it
 * read of those that aren't as they were made. */
static PyObject *
api_crowd(Py_ssize_t n, PyObject *f, Py_ssize_t size)
{
    PyObject *lists = PyTuple_New(n), *told = PyList_New(0);
    for (Py_ssize_t i = 0; i < n; i++) {
        PyObject *l = PyList_New(size);
        for (Py_ssize_t k = 0; k < size; k++) {
            PyList_SET_ITEM(l, k, PyLong_FromSsize_t(k));
        }
        PyTuple_SET_ITEM(lists, i, l);
    }
    for (long turn = 0;; turn++) {
        PyObject *last = PyTuple_GET_ITEM(lists, n - 1);
        if (PyList_GET_SIZE(last) > 0) {
            PyObject *old = PyList_GET_ITEM(last, 0);
            PyList_SET_ITEM(last, 0, PyLong_FromLong(turn));
            Py_DECREF(old);
        }
        PyObject *r = PyObject_CallFunction(f, "Ol", lists, turn);
        if (r == NULL) {
            Py_CLEAR(told);
            break;
        }
        PyObject *now = PyList_New(0);
        for (Py_ssize_t i = 0; i < n; i++) {
            PyObject *l = PyTuple_GET_ITEM(lists, i);
            Py_ssize_t k = 0, len = PyList_GET_SIZE(l);
            while (k < len && len == size && PyLong_Check(PyList_GET_ITEM(l, k)) &&
                   PyLong_AsSsize_t(PyList_GET_ITEM(l, k)) == k) {
                k++;
            }
            if (k == len && len == size) {
                continue;
            }
            PyObject *items = PyTuple_New(len);
            for (k = 0; k < len; k++) {
                PyTuple_SET_ITEM(items, k, Py_NewRef(PyList_GET_ITEM(l, k)));
            }
            PyObject *one = Py_BuildValue("(nN)", i, items);
            PyList_Append(now, one);
            Py_DECREF(one);
        }
        PyList_Append(told, now);
        Py_DECREF(now);
        int done = r == Py_None;
        Py_DECREF(r);
        if (done) {
            break;
        }
    }
    Py_DECREF(lists);
    return told;
}

/* A trace function that tells the list `log` of each event. */
static int
api_tracer(PyObject *log, PyFrameObject *frame, int what, PyObject *value)
{
    PyCodeObject *code = PyFrame_GetCode(frame);
    PyObject *told = value == NULL
        ? Py_BuildValue("(iOis)", what, code->co_name, PyFrame_GetLineNumber(frame), "NULL")
        : Py_BuildValue("(iOiO)", what, code->co_name, PyFrame_GetLineNumber(frame), value);
    int failed = told == NULL || PyList_Append(log, told) < 0;
    Py_XDECREF(told);
    Py_DECREF(code);
    if (!failed && value != NULL && PyUnicode_Check(value)
        && PyUnicode_CompareWithASCIIString(value, "refuse") == 0) {
        PyErr_SetString(PyExc_LookupError, "refused");
        return -1;
    }
    return failed ? -1 : 0;
}

/* A call that waits: `arg` is called. */
static int
api_pending(void *arg)
{
    PyObject *f = arg, *r = PyObject_CallNoArgs(f);
    Py_DECREF(f);
    Py_XDECREF(r);
    return r == NULL ? -1 : 0;
}

static PyObject *
api_next(PyObject *dict, PyObject *each)
{
    /* What PyDict_Next lends; `each` may be NULL, or is called between two
     * steps, when the loop sets the entry to what it returns. */
    PyObject *out = PyList_New(0), *k, *v;
    Py_ssize_t at = 0;
    while (out != NULL && PyDict_Next(dict, &at, &k, &v)) {
        PyObject *pair = PyTuple_Pack(2, k, v);
        int r = pair == NULL ? -1 : PyList_Append(out, pair);
        Py_XDECREF(pair);
        if (r == 0 && each != NULL) {
            PyObject *w = PyObject_CallFunctionObjArgs(each, k, v, NULL);
            r = w == NULL ? -1 : PyDict_SetItem(dict, k, w);
            /* (The key is the dictionary's own still.) */
            if (r == 0 && PyDict_GetItemWithError(dict, k) != w) {
                PyErr_SetString(PyExc_AssertionError, "another object");
                r = -1;
            }
            Py_XDECREF(w);
        }
        if (r < 0) {
            Py_CLEAR(out);
        }
    }
    return out;
}

static PyObject *
api_view(PyObject *o, PyObject *add)
{
    /* The items that C reads (and, with `add`, changes) through the fields
     * of a memory view of doubles or bytes. */
    PyObject *mv = PyMemoryView_FromObject(o);
    if (mv == NULL) {
        return NULL;
    }
    Py_buffer *b = PyMemoryView_GET_BUFFER(mv);
    PyObject *out = PyList_New(0);
    Py_ssize_t at[4] = {0};
    Py_ssize_t n = b->len / b->itemsize;
    for (Py_ssize_t i = 0; out != NULL && i < n; i++) {
        char *p = b->buf;
        for (int d = 0; d < b->ndim; d++) {
            p += at[d] * b->strides[d];
        }
        if (add != NULL) {
            *(unsigned char *)p += (unsigned char)PyLong_AsLong(add);
        }
        PyObject *x = PyLong_FromLong(*(unsigned char *)p);
        if (x == NULL || PyList_Append(out, x) < 0) {
            Py_CLEAR(out);
        }
        Py_XDECREF(x);
        for (int d = b->ndim - 1; d >= 0 && ++at[d] == b->shape[d]; d--) {
            at[d] = 0;
        }
    }
    Py_DECREF(mv);
    return out;
}

static PyObject *
api_buffer(PyObject *o, int flags)
{
    Py_buffer b;
    if (PyObject_GetBuffer(o, &b, flags) < 0) {
        return NULL;
    }
    PyObject *r = Py_BuildValue("(y#niniNNNO)", (char *)b.buf, b.len, b.len, b.readonly,
                                b.itemsize, b.ndim,
                                b.format ? PyUnicode_FromString(b.format) : Py_NewRef(Py_None),
                                b.shape ? PyLong_FromSsize_t(b.shape[0]) : Py_NewRef(Py_None),
                                b.strides ? PyLong_FromSsize_t(b.strides[0]) : Py_NewRef(Py_None),
                                b.obj);
    PyBuffer_Release(&b);
    if (b.obj != NULL) {
        PyErr_SetString(PyExc_AssertionError, "a released buffer has no object");
        Py_CLEAR(r);
    }
    return r;
}

/* Blocks that are no objects, freed as Cython's array frees its shape and
   strides: whatever stands where an object has its type isn't one. */
static PyObject *
values_blocks(PyObject *self, PyObject *Py_UNUSED(ignored))
{
    static const Py_ssize_t words[] = {0, 1, 8, 24, 4096, -8, 0x7ffffff8};
    Py_ssize_t freed = 0;
    for (size_t size = 1; size <= 64; size *= 2) {
        for (size_t j = 0; j < sizeof(words) / sizeof(words[0]); j++) {
            Py_ssize_t *p = (Py_ssize_t *)PyObject_Malloc(size * sizeof(Py_ssize_t));
            if (p == NULL) {
                return PyErr_NoMemory();
            }
            for (size_t k = 0; k < size; k++) {
                p[k] = words[j];
            }
            PyObject_Free(p);
            freed++;
        }
    }
    return PyLong_FromSsize_t(freed);
}

/* A list's items, or how many a dictionary or a set has, by the macros. */
static PyObject *
api_struct(PyObject *o)
{
    if (PyList_CheckExact(o)) {
        PyObject *v = PyTuple_New(PyList_GET_SIZE(o));
        for (Py_ssize_t j = 0; v != NULL && j < PyList_GET_SIZE(o); j++) {
            PyTuple_SET_ITEM(v, j, Py_NewRef(PyList_GET_ITEM(o, j)));
        }
        return v;
    }
    return PyLong_FromSsize_t(PyDict_CheckExact(o) ? PyDict_GET_SIZE(o)
                              : PyAnySet_CheckExact(o) ? PySet_GET_SIZE(o) : -1);
}

/* `a op b`, then `(a op b) op b`, whose first operand C made. */
static PyObject *
api_arith(const char *op, PyObject *a, PyObject *b)
{
    binaryfunc f;
    if (strcmp(op, "+") == 0) f = PyNumber_Add;
    else if (strcmp(op, "-") == 0) f = PyNumber_Subtract;
    else if (strcmp(op, "*") == 0) f = PyNumber_Multiply;
    else if (strcmp(op, "/") == 0) f = PyNumber_TrueDivide;
    else if (strcmp(op, "//") == 0) f = PyNumber_FloorDivide;
    else if (strcmp(op, "%") == 0) f = PyNumber_Remainder;
    else if (strcmp(op, "&") == 0) f = PyNumber_And;
    else if (strcmp(op, "|") == 0) f = PyNumber_Or;
    else if (strcmp(op, "^") == 0) f = PyNumber_Xor;
    else if (strcmp(op, "<<") == 0) f = PyNumber_Lshift;
    else f = PyNumber_Rshift;
    PyObject *once = f(a, b);
    if (once == NULL) return NULL;
    PyObject *twice = f(once, b);
    if (twice == NULL) PyErr_Clear();
    return Py_BuildValue("(NN)", once, twice != NULL ? twice : Py_NewRef(Py_None));
}

static long capsules_ended = 0;

static void
capsule_end(PyObject *capsule)
{
    if (PyCapsule_IsValid(capsule, "values.kept")) {
        Py_DECREF((PyObject *)PyCapsule_GetPointer(capsule, "values.kept"));
        capsules_ended += 1;
    }
}

/* An item of a list in the list that a dictionary has as `key`, by the
 * macros: read, written (with `v`), or the inner list kept (`how` 2), to be
 * written in later without the outer one (`how` 3), or let go of (4). */
static PyObject *
api_page(int how, PyObject *d, PyObject *where, PyObject *v)
{
    static PyObject *page_kept = NULL;
    PyObject *key;
    Py_ssize_t i, j;
    if (!PyArg_ParseTuple(where, "Onn", &key, &i, &j)) return NULL;
    PyObject *page = page_kept;
    if (how < 3) {
        PyObject *pages = PyDict_GetItemWithError(d, key);
        if (pages == NULL) return NULL;
        page = PyList_GET_ITEM(pages, i);
    }
    if (how == 2) {
        Py_XSETREF(page_kept, Py_NewRef(page));
        return Py_NewRef(Py_None);
    }
    if (how == 4) {
        Py_CLEAR(page_kept);
        return Py_NewRef(Py_None);
    }
    if (how == 0) return Py_NewRef(PyList_GET_ITEM(page, j));
    PyObject *old = PyList_GET_ITEM(page, j);
    PyList_SET_ITEM(page, j, Py_NewRef(v));
    return old;
}

/* What a function that C makes by itself gets as its first argument. */
static PyObject *
made_self(PyObject *self, PyObject *Py_UNUSED(ignored))
{
    if (self == NULL) return PyUnicode_FromString("NULL");
    return Py_NewRef(self);
}

static PyMethodDef made_self_def = {"made_self", made_self, METH_NOARGS, NULL};

static PyObject *
values_api(PyObject *self, PyObject *const *args, Py_ssize_t n)
{
    const char *name = PyUnicode_AsUTF8(args[0]);
    PyObject *a = n > 1 ? args[1] : NULL, *b = n > 2 ? args[2] : NULL, *c = n > 3 ? args[3] : NULL;
    PyObject *r = NULL;
    int i = 0;
#define IS(s) (strcmp(name, s) == 0)
#define DONE(e) do { i = (e); return i < 0 ? NULL : PyLong_FromLong(i); } while (0)
#define LENT(e) do { r = (e); if (r != NULL) return Py_NewRef(r); if (PyErr_Occurred()) return NULL; \
                     return PyUnicode_FromString("nothing"); } while (0)
    if (IS("dict_get")) LENT(PyDict_GetItem(a, b));
    if (IS("dict_getwe")) LENT(PyDict_GetItemWithError(a, b));
    if (IS("dict_getstr")) LENT(PyDict_GetItemString(a, PyUnicode_AsUTF8(b)));
    if (IS("dict_getref")) {
        i = PyDict_GetItemRef(a, b, &r);
        return i < 0 ? NULL : Py_BuildValue("(iN)", i, r ? r : Py_NewRef(Py_None));
    }
    if (IS("dict_set")) DONE(PyDict_SetItem(a, b, c));
    if (IS("dict_setstr")) DONE(PyDict_SetItemString(a, PyUnicode_AsUTF8(b), c));
    if (IS("dict_del")) DONE(PyDict_DelItem(a, b));
    if (IS("dict_has")) DONE(PyDict_Contains(a, b));
    if (IS("dict_default")) LENT(PyDict_SetDefault(a, b, c));
    if (IS("dict_pop")) {
        i = PyDict_Pop(a, b, &r);
        return i < 0 ? NULL : Py_BuildValue("(iN)", i, r ? r : Py_NewRef(Py_None));
    }
    if (IS("dict_next")) return api_next(a, b);
    if (IS("dict_same")) {
        /* The same key twice gives the same pointer, with no reference held. */
        r = PyDict_GetItemWithError(a, b);
        return PyBool_FromLong(r != NULL && r == PyDict_GetItemWithError(a, b));
    }
    if (IS("dict_items_of")) {
        /* The items of a list in a dictionary, by the macros. */
        r = PyDict_GetItemWithError(a, b);
        return r == NULL ? NULL : api_struct(r);
    }
    if (IS("dict_poke")) {
        /* A list in a dictionary, written as the macros do through the
         * borrowed reference. */
        r = PyDict_GetItemWithError(a, b);
        if (r == NULL || !PyList_CheckExact(r) || PyList_GET_SIZE(r) == 0) {
            return PyErr_Occurred() ? NULL : Py_NewRef(Py_False);
        }
        PyObject *old = PyList_GET_ITEM(r, 0);
        PyList_SET_ITEM(r, 0, Py_NewRef(c));
        Py_DECREF(old);
        return Py_NewRef(Py_True);
    }
    if (IS("put_call")) {
        /* The first item of the list written as a macro writes it. */
        PyObject *old = PyList_GET_ITEM(a, 0);
        PyList_SET_ITEM(a, 0, Py_NewRef(b));
        Py_DECREF(old);
        return c == Py_None ? Py_NewRef(c) : PyObject_CallNoArgs(c);
    }
    if (IS("traced") || IS("profiled")) {
        /* `b` called with a trace function in C, which tells the list `a`. */
        void (*set)(Py_tracefunc, PyObject *) = IS("traced") ? PyEval_SetTrace : PyEval_SetProfile;
        set(api_tracer, a);
        r = PyObject_CallNoArgs(b);
        PyObject *error = PyErr_GetRaisedException();
        set(NULL, NULL);
        PyErr_SetRaisedException(error);
        return r;
    }
    if (IS("pending")) {
        if (Py_AddPendingCall(api_pending, Py_NewRef(a)) < 0) {
            Py_DECREF(a);
            return Py_NewRef(Py_False);
        }
        Py_RETURN_TRUE;
    }
    if (IS("make_pending")) DONE(Py_MakePendingCalls());
    if (IS("signals")) {
        /* Up to `a` looks for a signal; how many it took. */
        for (i = 0; i < PyLong_AsLong(a); i++) {
            if (PyErr_CheckSignals() < 0) {
                return NULL;
            }
        }
        return PyLong_FromLong(i);
    }
    if (IS("frames")) {
        /* The code's name and the line of each running frame. */
        PyObject *all = PyList_New(0);
        PyFrameObject *f = PyThreadState_GetFrame(PyThreadState_Get());
        while (f != NULL) {
            PyCodeObject *code = PyFrame_GetCode(f);
            PyObject *one = Py_BuildValue("(OiN)", code->co_name, PyFrame_GetLineNumber(f),
                                          PyBool_FromLong(PyFrame_GetLasti(f) >= 0));
            PyFrameObject *back = PyFrame_GetBack(f);
            PyList_Append(all, one);
            Py_XDECREF(one);
            Py_DECREF(code);
            Py_DECREF(f);
            f = back;
        }
        return all;
    }
    if (IS("context_copy")) return PyContext_Copy(a);
    if (IS("context_run")) {
        /* `a` called in a copy of the current context, which is given back
         * if `b` is true. */
        PyObject *context = PyContext_CopyCurrent();
        if (context == NULL) return NULL;
        if (PyContext_Enter(context) < 0) {
            Py_DECREF(context);
            return NULL;
        }
        r = PyObject_CallNoArgs(a);
        PyObject *error = PyErr_GetRaisedException();
        int left = PyContext_Exit(context);
        if (error != NULL) PyErr_SetRaisedException(error);
        if (r != NULL && left < 0) Py_CLEAR(r);
        if (r != NULL && PyObject_IsTrue(b)) Py_SETREF(r, Py_NewRef(context));
        Py_DECREF(context);
        return r;
    }
    if (IS("context_set")) return PyContextVar_Set(a, b);
    if (IS("context_reset")) DONE(PyContextVar_Reset(a, b));
    if (IS("append_and_del")) {
        r = Py_NewRef(a);
        PyUnicode_AppendAndDel(&r, Py_NewRef(b));
        return r;
    }
    if (IS("dict_getstrwe")) {
        _Py_COMP_DIAG_PUSH
        _Py_COMP_DIAG_IGNORE_DEPR_DECLS
        LENT(_PyDict_GetItemStringWithError(a, PyUnicode_AsUTF8(b)));
        _Py_COMP_DIAG_POP
    }
    if (IS("is")) {
        int (*is)(PyObject *, PyObject *) = Py_Is;
        int (*none)(PyObject *) = Py_IsNone, (*yes)(PyObject *) = Py_IsTrue,
            (*no)(PyObject *) = Py_IsFalse;
        return Py_BuildValue("iiii", is(a, b), none(a), yes(a), no(a));
    }
    if (IS("append_call")) {
        /* The items of the tuple `b` appended to the list as Cython's macro
           does it where there's room, with a call after each. */
        for (Py_ssize_t i = 0; i < PyTuple_GET_SIZE(b); i++) {
            PyObject *x = PyTuple_GET_ITEM(b, i), *r;
            PyListObject *l = (PyListObject *)a;
            Py_ssize_t n = Py_SIZE(l);
            if (l->allocated > n) {
                PyList_SET_ITEM(a, n, Py_NewRef(x));
                Py_SET_SIZE(l, n + 1);
            }
            else if (PyList_Append(a, x) < 0) {
                return NULL;
            }
            if ((r = PyObject_CallNoArgs(c)) == NULL) {
                return NULL;
            }
            Py_DECREF(r);
        }
        Py_RETURN_NONE;
    }
    if (IS("page_get")) return api_page(0, a, b, NULL);
    if (IS("page_set")) return api_page(1, a, b, c);
    if (IS("page_keep")) return api_page(2, a, b, NULL);
    if (IS("page_write")) return api_page(3, a, b, c);
    if (IS("page_drop")) return api_page(4, a, b, NULL);
    if (IS("list_at")) LENT(PyList_GetItem(a, PyLong_AsSsize_t(b)));
    if (IS("list_ref")) return PyList_GetItemRef(a, PyLong_AsSsize_t(b));
    if (IS("list_put")) DONE(PyList_SetItem(a, PyLong_AsSsize_t(b), Py_NewRef(c)));
    if (IS("list_pop")) {
        /* The item at `b`, taken out by a slice, that only the list had. */
        DONE(PyList_SetSlice(a, PyLong_AsSsize_t(b), PyLong_AsSsize_t(b) + 1, NULL));
    }
    if (IS("tuple_at")) LENT(PyTuple_GetItem(a, PyLong_AsSsize_t(b)));
    if (IS("char_at")) {
        Py_UCS4 u = PyUnicode_ReadChar(a, PyLong_AsSsize_t(b));
        return u == (Py_UCS4)-1 && PyErr_Occurred() ? NULL : PyLong_FromUnsignedLong(u);
    }
    if (IS("steps")) {
        /* A set, a frozen one, and a tuple of the items of `a`, each let go
         * of, with a call of `b` after each. */
        for (i = 0; i < 3; i++) {
            r = i == 0 ? PySet_New(a) : i == 1 ? PyFrozenSet_New(a) : PySequence_Tuple(a);
            if (r == NULL) return NULL;
            Py_DECREF(r);
            if ((r = PyObject_CallNoArgs(b)) == NULL) return NULL;
            Py_DECREF(r);
        }
        Py_RETURN_NONE;
    }
    if (IS("index")) return PyNumber_Index(a);
    if (IS("import")) {
        /* `a` is (name, globals, fromlist), `b` the level. */
        PyObject *globals = PyTuple_GET_ITEM(a, 1), *from = PyTuple_GET_ITEM(a, 2);
        return PyImport_ImportModuleLevelObject(
            PyTuple_GET_ITEM(a, 0), globals == Py_None ? NULL : globals, NULL,
            from == Py_None ? NULL : from, (int)PyLong_AsLong(b));
    }
    if (IS("generic_set")) DONE(PyObject_GenericSetAttr(a, b, c == Py_None ? NULL : c));
    if (IS("slot")) {
        /* Whether the type `a` has the slot `b`, and whether it is `c`'s. */
        void *f = PyType_GetSlot((PyTypeObject *)a, (int)PyLong_AsLong(b));
        if (f == NULL && PyErr_Occurred()) {
            return NULL;
        }
        void *g = PyType_GetSlot((PyTypeObject *)c, (int)PyLong_AsLong(b));
        return Py_BuildValue("(ii)", f != NULL, f == g);
    }
    if (IS("up")) {
        /* As PyO3 looks for the traversal that comes after a type's own: up
         * the bases to it, and on to the first that differs. */
        PyTypeObject *t = (PyTypeObject *)a;
        void *own = PyType_GetSlot(t, Py_tp_traverse), *next = own;
        while (own != NULL && next == own) {
            if (t == &PyBaseObject_Type) {
                break;
            }
            t = (PyTypeObject *)PyType_GetSlot(t, Py_tp_base);
            if (t == NULL) {
                PyErr_SetString(PyExc_SystemError, "a type with no base");
                return NULL;
            }
            next = PyType_GetSlot(t, Py_tp_traverse);
        }
        return PyType_GetName(t);
    }
    if (IS("own_slots")) {
        PyTypeObject *t = (PyTypeObject *)a;
#define SAME(slot, field) (PyType_GetSlot(t, slot) == (void *)t->field)
        int same = (t->tp_base == NULL || SAME(Py_tp_base, tp_base)) && SAME(Py_tp_bases, tp_bases)
                   && SAME(Py_tp_doc, tp_doc) && SAME(Py_tp_methods, tp_methods)
                   && SAME(Py_tp_members, tp_members)
                   && SAME(Py_tp_getset, tp_getset);
#undef SAME
        return PyBool_FromLong(same);
    }
    if (IS("next_items")) {
        /* The items of the iterator `a`, or its error. */
        PyObject *all = PyList_New(0), *item;
        int more;
        while ((more = PyIter_NextItem(a, &item)) == 1) {
            if (PyList_Append(all, item) < 0) {
                return NULL;
            }
            Py_DECREF(item);
        }
        if (item != NULL || (more == 0) != (PyErr_Occurred() == NULL)) {
            PyErr_SetString(PyExc_SystemError, "an answer that isn't one");
        }
        if (PyErr_Occurred()) {
            Py_CLEAR(all);
        }
        return all;
    }
    if (IS("tail")) {
        /* `a` is (text, part), `b` (start, end), and `c` the direction. */
        Py_ssize_t n = PyUnicode_Tailmatch(
            PyTuple_GET_ITEM(a, 0), PyTuple_GET_ITEM(a, 1),
            PyLong_AsSsize_t(PyTuple_GET_ITEM(b, 0)),
            PyLong_AsSsize_t(PyTuple_GET_ITEM(b, 1)), (int)PyLong_AsLong(c));
        return n == -1 ? NULL : PyLong_FromSsize_t(n);
    }
    if (IS("to_bytes")) {
        /* The integer `a` in `b` bytes; `c` is (little, signed, raise). */
        unsigned char to[32];
        memset(to, 0x55, sizeof to);
        long n = PyLong_AsLong(b);
        int done = _PyLong_AsByteArray(
            (PyLongObject *)a, to, (size_t)n,
            (int)PyLong_AsLong(PyTuple_GET_ITEM(c, 0)),
            (int)PyLong_AsLong(PyTuple_GET_ITEM(c, 1)),
            (int)PyLong_AsLong(PyTuple_GET_ITEM(c, 2)));
        if (PyErr_Occurred()) {
            return NULL;
        }
        return Py_BuildValue("(iy#)", done, to, (Py_ssize_t)n);
    }
    if (IS("strides")) {
        Py_ssize_t shape[3] = {2, 3, 5}, at[3] = {0, 0, 0};
        PyBuffer_FillContiguousStrides(3, shape, at, (int)PyLong_AsLong(a),
                                       (char)PyLong_AsLong(b));
        return Py_BuildValue("(nnn)", at[0], at[1], at[2]);
    }
    if (IS("extend_inside")) {
        return _PyList_Extend((PyListObject *)a, b);
    }
    if (IS("clear")) {
        PyDict_Clear(a);
        return PyErr_Occurred() ? NULL : Py_NewRef(a);
    }
    if (IS("spec_type")) {
        /* A type with no slots of its own over the class `a`, as protobuf
         * makes to read `type`'s; with `b`, what its attribute slot reads
         * for that name on `a`. */
        static PyType_Slot none[] = {{0, NULL}};
        static PyType_Spec spec = {
            .name = "_values.Plain",
            .flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
            .slots = none,
        };
        PyObject *t = PyType_FromSpecWithBases(&spec, a);
        if (t == NULL || b == NULL || b == Py_None) {
            return t;
        }
        getattrofunc get = PyType_GetSlot((PyTypeObject *)t, Py_tp_getattro);
        Py_DECREF(t);
        if (get == NULL) {
            Py_RETURN_NONE;
        }
        return get(a, b);
    }
    if (IS("indexes")) {
        /* What `a` is as an integer, or `b` after the error is cleared, as
         * NumPy asks of an index. */
        r = PyNumber_Index(a);
        if (r == NULL && PyErr_ExceptionMatches(PyExc_TypeError)) {
            PyErr_Clear();
            return Py_NewRef(b);
        }
        return r;
    }
    if (IS("capsule")) {
        /* A capsule that holds `a`; with no arguments, how many ended. */
        if (a == NULL) return PyLong_FromLong(capsules_ended);
        r = PyCapsule_New(a, "values.kept", capsule_end);
        if (r != NULL) Py_INCREF(a);
        return r;
    }
    if (IS("in_capsule")) {
        r = PyCapsule_GetPointer(a, "values.kept");
        return Py_XNewRef(r);
    }
    if (IS("lent")) {
        /* The list that a dictionary has, borrowed from here on (None: the
         * dictionary that `keep` was given first, which must stay kept);
         * with no arguments, what the macros have of it now. */
        static PyObject *lent = NULL;
        if (a == NULL) {
            return lent == NULL ? Py_NewRef(Py_None) : api_struct(lent);
        }
        lent = PyDict_GetItemWithError(a == Py_None ? PyTuple_GET_ITEM(kept, 0) : a, b);
        return lent == NULL ? Py_NewRef(Py_None) : api_struct(lent);
    }
    if (IS("dict_parts")) {
        return Py_BuildValue("(NNN)", PyDict_Keys(a), PyDict_Values(a), PyDict_Items(a));
    }
    if (IS("mapping_parts")) {
        return Py_BuildValue("(NNN)", PyMapping_Keys(a), PyMapping_Values(a), PyMapping_Items(a));
    }
    if (IS("dict_new")) {
        r = PyDict_New();
        for (Py_ssize_t k = 1; k + 1 < n; k += 2) {
            if (PyDict_SetItem(r, args[k], args[k + 1]) < 0) {
                Py_DECREF(r);
                return NULL;
            }
        }
        return PyDict_GET_SIZE(r) == PyDict_Size(r) ? r : NULL;
    }
    if (IS("arith")) return api_arith(PyUnicode_AsUTF8(a), b, c);
    if (IS("subtype")) return PyBool_FromLong(PyType_IsSubtype((PyTypeObject *)a, (PyTypeObject *)b));
    if (IS("compare")) return PyObject_RichCompare(b, c, (int)PyLong_AsLong(a));
    if (IS("compare_bool")) DONE(PyObject_RichCompareBool(b, c, (int)PyLong_AsLong(a)));
    if (IS("sum")) {
        /* The items of an iterator, added up in C. */
        PyObject *it = PyObject_GetIter(a), *x, *t = PyLong_FromLong(0);
        while (it != NULL && t != NULL && (x = PyIter_Next(it)) != NULL) {
            PyObject *u = PyNumber_Add(t, x);
            Py_DECREF(x);
            Py_SETREF(t, u);
        }
        Py_XDECREF(it);
        if (PyErr_Occurred()) Py_CLEAR(t);
        return t;
    }
    if (IS("set_new")) return PySet_New(a);
    if (IS("frozen_new")) return PyFrozenSet_New(a);
    if (IS("hash")) {
        Py_hash_t h = PyObject_Hash(a);
        return h == -1 ? NULL : PyLong_FromSsize_t(h);
    }
    if (IS("seq_has")) DONE(PySequence_Contains(a, b));
    if (IS("setattr")) DONE(PyObject_SetAttr(a, b, c));
    if (IS("vector")) return PyObject_Vectorcall(a, args + 2, n - 2, NULL);
    if (IS("new_function")) {
        /* With a self and a module, Ellipsis for NULL. */
        return PyCFunction_NewEx(&made_self_def, args[1] == Py_Ellipsis ? NULL : args[1],
                                 args[2] == Py_Ellipsis ? NULL : args[2]);
    }
    if (IS("vector_method")) return PyObject_VectorcallMethod(a, args + 2, n - 2, NULL);
    if (IS("all_of")) {
        /* What an iterator over `a` gives, and the error that ends it. */
        PyObject *it = PyObject_GetIter(a), *x;
        if (it == NULL || (r = PyList_New(0)) == NULL) {
            Py_XDECREF(it);
            return NULL;
        }
        while ((x = PyIter_Next(it)) != NULL) {
            i = PyList_Append(r, x);
            Py_DECREF(x);
        }
        Py_DECREF(it);
        x = PyErr_GetRaisedException();
        return Py_BuildValue("(NN)", r, x != NULL ? x : Py_NewRef(Py_None));
    }
    if (IS("crowd")) return api_crowd(PyLong_AsSsize_t(a), b, PyLong_AsSsize_t(c));
    if (IS("set_has")) DONE(PySet_Contains(a, b));
    if (IS("set_add")) DONE(PySet_Add(a, b));
    if (IS("set_discard")) DONE(PySet_Discard(a, b));
    if (IS("get")) return PyObject_GetItem(a, b);
    if (IS("set")) DONE(PyObject_SetItem(a, b, c));
    if (IS("del")) DONE(PyObject_DelItem(a, b));
    if (IS("hash")) {
        Py_hash_t h = PyObject_Hash(a);
        return h == -1 ? NULL : PyLong_FromSsize_t(h);
    }
    if (IS("size")) {
        Py_ssize_t k = PyObject_Size(a);
        return k < 0 ? NULL : PyLong_FromSsize_t(k);
    }
    if (IS("list")) return PySequence_List(a);
    if (IS("tuple")) return PySequence_Tuple(a);
    if (IS("astuple")) return PyList_AsTuple(a);
    if (IS("sort")) DONE(PyList_Sort(a));
    if (IS("reverse")) DONE(PyList_Reverse(a));
    if (IS("insert")) DONE(PyList_Insert(a, PyLong_AsSsize_t(b), c));
    if (IS("append")) DONE(PyList_Append(a, b));
    if (IS("kept")) {
        /* What `keep` was given, as the macros have it. */
        PyObject *out = PyList_New(0);
        for (Py_ssize_t k = 0; out != NULL && kept != NULL && k < PyTuple_GET_SIZE(kept); k++) {
            PyObject *v = api_struct(PyTuple_GET_ITEM(kept, k));
            if (v == NULL || PyList_Append(out, v) < 0) {
                Py_CLEAR(out);
            }
            Py_XDECREF(v);
        }
        return out;
    }
    if (IS("after")) {
        /* `b()`, and what the macros have of `a` then. */
        r = PyObject_CallNoArgs(b);
        if (r == NULL) {
            return NULL;
        }
        Py_DECREF(r);
        return api_struct(a);
    }
    if (IS("checks")) {
        return Py_BuildValue("(iiiiii)", PySequence_Check(a), PyMapping_Check(a), PyNumber_Check(a),
                             PyObject_CheckBuffer(a), PyIndex_Check(a), PyCallable_Check(a));
    }
    if (IS("number")) {
        /* `int(a)` and `float(a)`, and whether each is `a` itself. */
        PyObject *l = PyNumber_Long(a), *f = l == NULL ? NULL : PyNumber_Float(a);
        if (f == NULL) {
            Py_XDECREF(l);
            return NULL;
        }
        return Py_BuildValue("(NNii)", l, f, l == a, f == a);
    }
    if (IS("float")) return PyNumber_Float(a);
    if (IS("long")) return PyNumber_Long(a);
    if (IS("negative")) return PyNumber_Negative(a);
    if (IS("positive")) return PyNumber_Positive(a);
    if (IS("invert")) return PyNumber_Invert(a);
    if (IS("absolute")) return PyNumber_Absolute(a);
    if (IS("deep")) {
        /* Dictionaries, lists, and sets that C makes, in each other. */
        PyObject *top = PyList_New(0), *last = top;
        for (long k = PyLong_AsLong(a); top != NULL && k > 0; k--) {
            PyObject *d = PyDict_New(), *l = PyList_New(0), *t = PySet_New(NULL);
            if (PyList_Append(last, d) < 0 || PyList_Append(last, t) < 0 || PyDict_SetItemString(d, "l", l) < 0) {
                Py_CLEAR(top);
            }
            Py_DECREF(d);
            Py_DECREF(t);
            Py_DECREF(l);
            last = l;
        }
        return top;
    }
    if (IS("each")) {
        /* `for x in a: out.append(b(x))` */
        PyObject *out = PyList_New(0), *x, *it = PyObject_GetIter(a);
        while (it != NULL && (x = PyIter_Next(it)) != NULL) {
            r = b == NULL ? Py_NewRef(x) : PyObject_CallOneArg(b, x);
            Py_DECREF(x);
            if (r == NULL || PyList_Append(out, r) < 0) {
                Py_CLEAR(it);
            }
            Py_XDECREF(r);
        }
        Py_XDECREF(it);
        if (PyErr_Occurred()) {
            Py_CLEAR(out);
        }
        return out;
    }
    if (IS("method")) return PyObject_CallMethod(a, PyUnicode_AsUTF8(b), NULL);
    if (IS("method_o")) return PyObject_CallMethod(a, PyUnicode_AsUTF8(b), "O", c);
    if (IS("method_oi")) return PyObject_CallMethod(a, PyUnicode_AsUTF8(b), "Oi", c, 7);
    if (IS("method_t")) return PyObject_CallMethod(a, PyUnicode_AsUTF8(b), "(Oi)", c, 7);
    if (IS("method_args")) return PyObject_CallMethodObjArgs(a, b, c, n > 4 ? args[4] : NULL, NULL);
    if (IS("function")) return PyObject_CallFunction(a, NULL);
    if (IS("function_o")) return PyObject_CallFunction(a, "O", b);
    if (IS("function_sid")) return PyObject_CallFunction(a, "sid", "text", 5, 2.5);
    if (IS("call")) return PyObject_Call(a, b, c);
    if (IS("call0")) return PyObject_CallNoArgs(a);
    if (IS("call1")) return PyObject_CallOneArg(a, b);
    if (IS("getattr")) return PyObject_GetAttr(a, b);
    if (IS("getattrs")) return PyObject_GetAttrString(a, PyUnicode_AsUTF8(b));
    if (IS("generic")) return PyObject_GenericGetAttr(a, b);
    if (IS("holder")) {
        /* What NumPy's `frombuffer` keeps for as long as it uses the memory
         * of `a`: a view of it, if its type wants its buffers back. */
        PyBufferProcs *procs = Py_TYPE(a)->tp_as_buffer;
        if (procs == NULL || procs->bf_getbuffer == NULL) {
            return PyUnicode_FromString("no buffer");
        }
        return procs->bf_releasebuffer ? PyMemoryView_FromObject(a) : Py_NewRef(a);
    }
    if (IS("by_slot")) {
        /* The memory, by the type's own functions. */
        PyBufferProcs *procs = Py_TYPE(a)->tp_as_buffer;
        Py_buffer view;
        if (procs->bf_getbuffer(a, &view, PyBUF_SIMPLE) < 0) {
            return NULL;
        }
        r = PyBytes_FromStringAndSize(view.buf, view.len);
        if (view.obj != a) {
            Py_SETREF(r, PyUnicode_FromString("another's"));
        }
        if (procs->bf_releasebuffer != NULL) {
            procs->bf_releasebuffer(a, &view);
        }
        Py_XDECREF(view.obj);
        return r;
    }
    if (IS("unpack")) {
        /* The bounds of the slice `a`, and of one made of its parts. */
        Py_ssize_t v[6];
        if (PySlice_Unpack(a, &v[0], &v[1], &v[2]) < 0) {
            return NULL;
        }
        PySliceObject *s = (PySliceObject *)a;
        PyObject *t = PySlice_New(s->start, s->stop, s->step);
        if (t == NULL || PySlice_Unpack(t, &v[3], &v[4], &v[5]) < 0) {
            Py_XDECREF(t);
            return NULL;
        }
        Py_DECREF(t);
        return Py_BuildValue("nnnnnn", v[0], v[1], v[2], v[3], v[4], v[5]);
    }
    if (IS("fast")) {
        PyObject *items = PySequence_Fast(a, "no sequence");
        if (items == NULL) {
            return NULL;
        }
        r = PyList_New(0);
        for (Py_ssize_t k = 0; r != NULL && k < PySequence_Fast_GET_SIZE(items); k++) {
            if (PyList_Append(r, PySequence_Fast_GET_ITEM(items, k)) < 0) {
                Py_CLEAR(r);
            }
        }
        Py_DECREF(items);
        return r;
    }
    if (IS("fast_list")) return PySequence_List(a);
    if (IS("fast_tuple")) return PySequence_Tuple(a);
    if (IS("setattr")) DONE(PyObject_SetAttr(a, b, c));
    if (IS("setattrs")) DONE(PyObject_SetAttrString(a, PyUnicode_AsUTF8(b), c));
    if (IS("raise")) {
        if (b == NULL) {
            PyErr_SetNone(a);
        }
        else {
            PyErr_SetString(a, PyUnicode_AsUTF8(b));
        }
        return NULL;
    }
    if (IS("dropped")) {
        /* Raised and cleared, `c` times, and then raised. */
        for (long k = PyLong_AsLong(c); k >= 0; k--) {
            PyErr_SetString(a, PyUnicode_AsUTF8(b));
            if (!PyErr_Occurred() || !PyErr_ExceptionMatches(a) || !PyErr_ExceptionMatches(PyExc_Exception)) {
                return PyUnicode_FromString("no match");
            }
            if (k > 0) {
                PyErr_Clear();
            }
        }
        return NULL;
    }
    if (IS("caught")) {
        /* What calling `a` raises, handed over and cleared. */
        r = PyObject_CallNoArgs(a);
        if (r != NULL) {
            return r;
        }
        return PyErr_GetRaisedException();
    }
    if (IS("text")) return PyUnicode_FromStringAndSize(PyBytes_AS_STRING(a), PyBytes_GET_SIZE(a));
    if (IS("texts")) return PyUnicode_FromString(PyBytes_AS_STRING(a));
    if (IS("bytes")) {
        /* The readers of bytes, by function: `b` is whether a null is
           allowed in them. */
        Py_ssize_t k = -1;
        char *p = NULL, *q;
        if (b == Py_True) {
            if (PyBytes_AsStringAndSize(a, &p, &k) < 0) return NULL;
        }
        else {
            if (PyBytes_AsStringAndSize(a, &p, NULL) < 0) return NULL;
            k = PyBytes_Size(a);
        }
        q = PyBytes_AsString(a);
        if (q == NULL) return NULL;
        if (p != q || q[k] != 0 || k != PyBytes_Size(a)) {
            PyErr_SetString(PyExc_AssertionError, "the bytes moved");
            return NULL;
        }
        return PyBytes_FromStringAndSize(q, k);
    }
    if (IS("bsize")) {
        Py_ssize_t k = PyBytes_Size(a);
        return k < 0 && PyErr_Occurred() ? NULL : PyLong_FromSsize_t(k);
    }
    if (IS("bchars")) {
        char *p = PyBytes_AsString(a);
        return p == NULL ? NULL : PyBytes_FromString(p);
    }
    if (IS("utf8")) {
        Py_ssize_t k, m;
        const char *p = PyUnicode_AsUTF8AndSize(a, &k), *q;
        if (p == NULL) {
            return NULL;
        }
        q = PyUnicode_AsUTF8AndSize(a, &m);
        if (p != q || k != m || p[k] != 0) {
            PyErr_SetString(PyExc_AssertionError, "the text moved");
            return NULL;
        }
        return PyBytes_FromStringAndSize(p, k);
    }
    if (IS("concat")) return PyUnicode_Concat(a, b);
    if (IS("buffer")) return api_buffer(a, (int)PyLong_AsLong(b));
    if (IS("view")) return api_view(a, b);
    if (IS("numbers")) {
        /* Numbers made and let go of between two that stay. */
        long v = PyLong_AsLong(a);
        PyObject *x = PyLong_FromLong(v);
        for (int k = 0; k < 5; k++) {
            Py_DECREF(PyLong_FromLong(v * k + 70000));
            Py_DECREF(PyFloat_FromDouble(v + k * 0.5));
        }
        PyObject *y = PyLong_FromLong(-v), *z = PyFloat_FromDouble(v + 0.25);
        if (PyLong_AsLong(x) != v || PyLong_AsLong(y) != -v || PyFloat_AS_DOUBLE(z) != v + 0.25) {
            PyErr_SetString(PyExc_AssertionError, "a number changed");
            return NULL;
        }
        return Py_BuildValue("(NNN)", x, y, z);
    }
#undef IS
#undef DONE
#undef LENT
    PyErr_SetString(PyExc_LookupError, name);
    return NULL;
}

/* ---- Formats: what each unit takes, and what it says of the rest ---- */

static long converted = 0; /* objects that `keep_object` made and still has */

static int
keep_object(PyObject *o, void *at)
{
    if (o == NULL) {
        converted--;
        Py_CLEAR(*(PyObject **)at);
        return 1;
    }
    if (o == Py_None) {
        return 0;
    }
    converted++;
    *(PyObject **)at = Py_NewRef(o);
    return Py_CLEANUP_SUPPORTED;
}

static PyObject *
from_view(Py_buffer *view)
{
    PyObject *r = Py_BuildValue("y#i", view->buf, view->len, view->readonly);
    PyBuffer_Release(view);
    return r;
}

/* The rest of the arguments, converted as the first says. */
static PyObject *
values_convert(PyObject *m, PyObject *args)
{
    const char *f = PyUnicode_AsUTF8(PyTuple_GET_ITEM(args, 0));
    PyObject *rest = PyTuple_GetSlice(args, 1, PyTuple_GET_SIZE(args));
    if (f == NULL || rest == NULL) {
        return NULL;
    }
    PyObject *r = NULL;
    /* `rest` lives as long as the module: what `O` gives is borrowed. */
    PyModule_Add(m, "last", rest);
#define AS(type, first, made)                       \
    {                                               \
        type v = first;                             \
        if (PyArg_ParseTuple(rest, f, &v)) {        \
            r = made;                               \
        }                                           \
        return r;                                   \
    }
    const char *unit = f + strspn(f, "|");
    switch (unit[1] != '\0' && strchr("*#!&", unit[1]) ? unit[1] : unit[0]) {
        case '*': AS(Py_buffer, {0}, from_view(&v))
        case '#': {
            const char *p = "none";
            Py_ssize_t n = 4;
            return PyArg_ParseTuple(rest, f, &p, &n) ? Py_BuildValue("y#", p, n) : NULL;
        }
        case '!': {
            PyObject *o = Py_None;
            return PyArg_ParseTuple(rest, f, &PyDict_Type, &o) ? Py_NewRef(o) : NULL;
        }
        case '&': {
            PyObject *o = NULL;
            if (!PyArg_ParseTuple(rest, f, keep_object, &o)) {
                return NULL;
            }
            converted--;
            return o;
        }
        case 'e': {
            char *p = NULL;
            if (!PyArg_ParseTuple(rest, f, "latin-1", &p)) {
                return NULL;
            }
            r = PyBytes_FromString(p);
            PyMem_Free(p);
            return r;
        }
        case 'b': case 'B': AS(unsigned char, 7, Py_BuildValue("i", v))
        case 'h': AS(short, 7, Py_BuildValue("h", v))
        case 'H': AS(unsigned short, 7, Py_BuildValue("H", v))
        case 'i': AS(int, 7, Py_BuildValue("i", v))
        case 'I': AS(unsigned int, 7, Py_BuildValue("I", v))
        case 'l': AS(long, 7, Py_BuildValue("l", v))
        case 'k': AS(unsigned long, 7, Py_BuildValue("k", v))
        case 'L': AS(long long, 7, Py_BuildValue("L", v))
        case 'K': AS(unsigned long long, 7, Py_BuildValue("K", v))
        case 'n': AS(Py_ssize_t, 7, Py_BuildValue("n", v))
        case 'd': AS(double, 7, Py_BuildValue("d", v))
        case 'D': {
            Py_complex v = {7, 7};
            return PyArg_ParseTuple(rest, f, &v) ? Py_BuildValue("D", &v) : NULL;
        }
        case 'c': AS(char, 'x', Py_BuildValue("c", v))
        case 'C': AS(int, 'x', Py_BuildValue("C", v))
        case 'p': AS(int, 7, Py_BuildValue("i", v))
        case 's': case 'z': AS(const char *, "none", Py_BuildValue("s", v))
        case 'y': AS(const char *, "none", Py_BuildValue("y", v))
        case '(': {
            int a = 0, c = 0;
            const char *s = NULL;
            return PyArg_ParseTuple(rest, f, &a, &s, &c) ? Py_BuildValue("(i(si))", a, s, c)
                                                         : NULL;
        }
        default: AS(PyObject *, Py_None, Py_NewRef(v))
    }
#undef AS
}

/* Whether a group of one or two units takes the sequence `args[1]`. */
static PyObject *
values_grouped(PyObject *Py_UNUSED(m), PyObject *args)
{
    Py_buffer at[4] = {{0}};
    const char *f = PyUnicode_AsUTF8(PyTuple_GET_ITEM(args, 0));
    PyObject *rest = PyTuple_GetSlice(args, 1, 2);
    int ok = strstr(f, "O&") != NULL
                 ? PyArg_ParseTuple(rest, f, keep_object, &at[0], &at[1], &at[2])
                 : PyArg_ParseTuple(rest, f, &at[0], &at[1], &at[2], &at[3]);
    if (ok && strchr(f, '*') != NULL) {
        PyBuffer_Release(&at[0]);
    }
    Py_DECREF(rest);
    return ok ? Py_NewRef(Py_True) : NULL;
}

/* What is left of five conversions of which one may fail. */
static PyObject *
values_cleaned(PyObject *Py_UNUSED(m), PyObject *args)
{
    PyObject *first = NULL, *second = NULL;
    Py_buffer view = {0};
    char *text = NULL;
    int n = 0;
    if (PyArg_ParseTuple(args, "O&y*esO&i:cleaned", keep_object, &first, &view, "utf-8", &text,
                         keep_object, &second, &n)) {
        PyErr_SetString(PyExc_AssertionError, "nothing to clean up");
        return NULL;
    }
    PyObject *type = Py_NewRef(PyErr_Occurred());
    PyErr_Clear();
    return Py_BuildValue("N(liii)", type, converted, first == NULL, view.obj == NULL,
                         text == NULL);
}

static PyObject *
values_by_name(PyObject *Py_UNUSED(m), PyObject *args, PyObject *kwargs)
{
    static char *names[] = {"", "b", "c", "d", NULL};
    int a = -1, b = -1, d = -1;
    const char *c = "-";
    if (!PyArg_ParseTupleAndKeywords(args, kwargs, "ii|s$i:by_name", names, &a, &b, &c, &d)) {
        return NULL;
    }
    return Py_BuildValue("iisi", a, b, c, d);
}

/* `es#` into a buffer of five bytes; `PyArg_Parse` of the object itself; and
 * `PyArg_UnpackTuple`. */
static PyObject *
values_parse(PyObject *Py_UNUSED(m), PyObject *args)
{
    const char *how = PyUnicode_AsUTF8(PyTuple_GET_ITEM(args, 0));
    PyObject *o = PyTuple_GET_ITEM(args, 1), *x = NULL, *y = NULL;
    int i, j;
    if (how == NULL) {
        return NULL;
    }
    switch (how[0]) {
        case 'r': {
            char room[5], *p = room;
            Py_ssize_t n = sizeof(room);
            return PyArg_Parse(o, "es#", "utf-8", &p, &n) ? Py_BuildValue("y#i", p, n, p == room)
                                                          : NULL;
        }
        case 'i': return PyArg_Parse(o, "i", &i) ? PyLong_FromLong(i) : NULL;
        case '(': return PyArg_Parse(o, "(ii)", &i, &j) ? Py_BuildValue("ii", i, j) : NULL;
        case '2': return PyArg_Parse(o, "ii:old", &i, &j) ? Py_BuildValue("ii", i, j) : NULL;
        default:
            return PyArg_UnpackTuple(o, "few", 1, 2, &x, &y) ? Py_BuildValue("OO", x, y ? y : x)
                                                             : NULL;
    }
}

static PyObject *
shout(void *text)
{
    return PyUnicode_FromFormat("%s!", (const char *)text);
}

static PyObject *
values_built(PyObject *Py_UNUSED(m), PyObject *Py_UNUSED(ignored))
{
    return Py_BuildValue("[N, z, y, (i i ), {s:p}, O&, U, ()]", Py_BuildValue(""), NULL, NULL, 1, 2,
                         "k", 5, shout, "hey", "u");
}

/* Where each of the values that `d` has under `keys` is, with no reference to
 * it kept in between. */
static PyObject *
values_places(PyObject *Py_UNUSED(m), PyObject *args)
{
    PyObject *d, *keys, *v;
    if (!PyArg_ParseTuple(args, "O!O!", &PyDict_Type, &d, &PyTuple_Type, &keys)) {
        return NULL;
    }
    PyObject *places = PyList_New(0);
    for (Py_ssize_t i = 0; i < PyTuple_GET_SIZE(keys); i++) {
        if (PyDict_GetItemRef(d, PyTuple_GET_ITEM(keys, i), &v) != 1) {
            Py_CLEAR(places);
            break;
        }
        PyObject *place = PyLong_FromVoidPtr(v);
        Py_DECREF(v);
        PyList_Append(places, place);
        Py_DECREF(place);
    }
    return places;
}

/* The functions that turn an `int` into C's numbers. */
static PyObject *
values_number(PyObject *Py_UNUSED(m), PyObject *args)
{
    int which;
    PyObject *o;
    unsigned long long v = 0;
    if (!PyArg_ParseTuple(args, "iO", &which, &o)) {
        return NULL;
    }
    switch (which) {
        case 0: v = (unsigned long long)PyLong_AsLong(o); break;
        case 1: v = (unsigned long long)PyLong_AsLongLong(o); break;
        case 2: v = PyLong_AsUnsignedLong(o); break;
        case 3: v = PyLong_AsUnsignedLongLong(o); break;
        case 4: v = (unsigned long long)PyLong_AsSsize_t(o); break;
        case 5: v = PyLong_AsSize_t(o); break;
        case 6: v = PyLong_AsUnsignedLongLongMask(o); break;
        case 7: v = (unsigned long long)PyNumber_AsSsize_t(o, NULL); break;
        case 8: v = (unsigned long long)PyNumber_AsSsize_t(o, PyExc_IndexError); break;
        default: v = (unsigned long long)PyLong_AsInt(o); break;
    }
    return PyErr_Occurred() ? NULL : PyLong_FromLongLong((long long)v);
}

/* ---- A metaclass that keeps more in each class than `type` does ---- */

typedef struct {
    long mark;
    PyObject *tag;
    long rest[14];
} Extra;

static PyTypeObject *Tagged = NULL;
static PyTypeObject *Message = NULL;
static newfunc type_new = NULL;
static getattrofunc type_getattro = NULL;
static Py_ssize_t type_size = 0;

static Extra *
extra_of(void *cls)
{
    return (Extra *)((char *)cls + type_size);
}

static PyObject *
tagged_new(PyTypeObject *Py_UNUSED(type), PyObject *args, PyObject *kwargs)
{
    static char *names[] = {"name", "bases", "dict", NULL};
    const char *name;
    PyObject *bases, *dict;
    if (!PyArg_ParseTupleAndKeywords(args, kwargs, "sO!O!:type", names, &name, &PyTuple_Type,
                                     &bases, &PyDict_Type, &dict)) {
        return NULL;
    }
    PyObject *tag = PyDict_GetItemString(dict, "TAG");
    if (tag == NULL) {
        return PyErr_Format(PyExc_TypeError, "no TAG in %s", name);
    }
    PyObject *given = Py_BuildValue("s(O)O", name, Message, dict);
    PyObject *cls = given ? type_new(Tagged, given, NULL) : NULL;
    Py_XDECREF(given);
    if (cls != NULL) {
        Extra *e = extra_of(cls);
        e->mark = 77;
        e->tag = Py_NewRef(tag);
        for (int i = 0; i < 14; i++) {
            e->rest[i] = -1;
        }
    }
    return cls;
}

static PyObject *
tagged_getattro(PyObject *cls, PyObject *name)
{
    if (PyUnicode_CompareWithASCIIString(name, "c_tag") == 0 && extra_of(cls)->mark == 77) {
        return Py_NewRef(extra_of(cls)->tag);
    }
    return type_getattro(cls, name);
}

typedef struct {
    PyObject_HEAD
    long mark;
} MessageObject;

static PyObject *
message_new(PyTypeObject *type, PyObject *Py_UNUSED(args), PyObject *Py_UNUSED(kwargs))
{
    MessageObject *o = (MessageObject *)PyType_GenericAlloc(type, 0);
    if (o != NULL) {
        o->mark = extra_of(type)->mark;
    }
    return (PyObject *)o;
}

static PyObject *
message_mark(PyObject *o, PyObject *Py_UNUSED(ignored))
{
    return PyLong_FromLong(((MessageObject *)o)->mark);
}

static PyMethodDef message_methods[] = {
    {"mark", message_mark, METH_NOARGS, NULL},
    {NULL, NULL, 0, NULL},
};
static PyType_Slot message_slots[] = {
    {Py_tp_new, message_new}, {Py_tp_methods, message_methods}, {0, NULL}};
static PyType_Spec message_spec = {"_values.Message", sizeof(MessageObject), 0,
                                   Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE, message_slots};
static PyType_Slot tagged_slots[] = {
    {Py_tp_new, tagged_new}, {Py_tp_getattro, tagged_getattro}, {0, NULL}};
static PyType_Spec tagged_spec = {"_values.Tagged", 0, 0,
                                  Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE, tagged_slots};

/* As protobuf has it: `type`'s own slots come from a class made for that, and
 * what each class keeps goes after `type.__basicsize__`. */
static int
add_tagged(PyObject *m)
{
    PyType_Slot none[] = {{0, NULL}};
    PyType_Spec spec = {"_values.Dummy", 0, 0, Py_TPFLAGS_DEFAULT, none};
    PyObject *bases = Py_BuildValue("(O)", &PyType_Type);
    PyTypeObject *dummy = (PyTypeObject *)PyType_FromSpecWithBases(&spec, bases);
    PyObject *size = PyObject_GetAttrString((PyObject *)&PyType_Type, "__basicsize__");
    if (dummy == NULL || size == NULL) {
        return -1;
    }
    type_new = (newfunc)PyType_GetSlot(dummy, Py_tp_new);
    type_getattro = (getattrofunc)PyType_GetSlot(dummy, Py_tp_getattro);
    type_size = PyLong_AsSsize_t(size);
    Py_DECREF(size);
    Py_DECREF(dummy);
    tagged_spec.basicsize = (int)(type_size + sizeof(Extra));
    Tagged = (PyTypeObject *)PyType_FromSpecWithBases(&tagged_spec, bases);
    Message = (PyTypeObject *)PyType_FromSpec(&message_spec);
    Py_DECREF(bases);
    return PyModule_AddObjectRef(m, "Tagged", (PyObject *)Tagged) < 0 ||
                   PyModule_AddObjectRef(m, "Message", (PyObject *)Message) < 0
               ? -1
               : 0;
}

/* ---- Ends ---- */

typedef struct {
    PyObject_HEAD
    PyObject *held;
} OwnerObject;

static Py_ssize_t owners_gone;
static PyObject *owner_risen;

static PyObject *
owner_new(PyTypeObject *type, PyObject *args, PyObject *Py_UNUSED(kwargs))
{
    PyObject *held = Py_None;
    if (!PyArg_ParseTuple(args, "|O", &held)) {
        return NULL;
    }
    allocfunc alloc = (allocfunc)PyType_GetSlot(type, Py_tp_alloc);
    OwnerObject *o = (OwnerObject *)alloc(type, 0);
    if (o != NULL) {
        o->held = Py_NewRef(held);
    }
    return (PyObject *)o;
}

/* Call what is held, and live on if that says so. */
static void
owner_finalize(PyObject *self)
{
    PyObject *held = ((OwnerObject *)self)->held;
    ((OwnerObject *)self)->held = NULL;
    if (held == NULL) {
        return;
    }
    PyObject *raised = PyErr_GetRaisedException();
    PyObject *r = PyCallable_Check(held) ? PyObject_CallNoArgs(held) : Py_NewRef(Py_None);
    if (r == NULL) {
        PyErr_WriteUnraisable(held);
    } else if (r == Py_True) {
        Py_XSETREF(owner_risen, Py_NewRef(self));
    }
    Py_XDECREF(r);
    Py_DECREF(held);
    PyErr_SetRaisedException(raised);
}

static void
owner_dealloc(PyObject *self)
{
    PyTypeObject *type = Py_TYPE(self);
    if (PyObject_CallFinalizerFromDealloc(self) < 0) {
        return;
    }
    owners_gone++;
    Py_CLEAR(((OwnerObject *)self)->held);
    freefunc release = (freefunc)PyType_GetSlot(type, Py_tp_free);
    release(self);
    Py_DECREF(type);
}

static PyObject *
values_gone(PyObject *m, PyObject *Py_UNUSED(ignored))
{
    Py_ssize_t n = owners_gone;
    owners_gone = 0;
    return PyLong_FromSsize_t(n);
}

static PyObject *
values_risen(PyObject *m, PyObject *Py_UNUSED(ignored))
{
    PyObject *o = owner_risen;
    owner_risen = NULL;
    return o != NULL ? o : Py_NewRef(Py_None);
}

static PyObject *
owner_at(PyObject *a, PyObject *b)
{
    return Py_BuildValue("(sNN)", "@", PyUnicode_FromString(Py_TYPE(a)->tp_name),
                         PyUnicode_FromString(Py_TYPE(b)->tp_name));
}

static PyObject *
owner_at_here(PyObject *a, PyObject *b)
{
    Py_XSETREF(((OwnerObject *)a)->held, Py_NewRef(b));
    return Py_NewRef(a);
}

/* What calls the type itself: each instance made this way holds a list. */
static PyObject *
holder_called(PyObject *type, PyObject *const *a, size_t n, PyObject *names)
{
    PyObject *args = PyTuple_Pack(1, PyVectorcall_NARGS(n) ? a[0] : Py_None);
    PyObject *o = args == NULL ? NULL : owner_new((PyTypeObject *)type, args, NULL);
    Py_XDECREF(args);
    return o;
}

/* Whether `o` has an entry point of its own for calls. */
static PyObject *
values_vectored(PyObject *m, PyObject *o)
{
    return PyBool_FromLong(PyVectorcall_Function(o) != NULL);
}

/* Three types: with both slots, with a destructor, and with a finalizer. The
 * first has an operator whose slot's number is above the others', and the
 * second a constructor for calls with a vector. */
static int
add_owners(PyObject *m)
{
    static PyType_Slot both[] = {
        {Py_tp_new, owner_new}, {Py_tp_dealloc, owner_dealloc},
        {Py_tp_finalize, owner_finalize}, {Py_nb_matrix_multiply, owner_at},
        {Py_nb_inplace_matrix_multiply, owner_at_here}, {0, NULL}};
    static PyType_Slot dealloc[] = {
        {Py_tp_new, owner_new}, {Py_tp_dealloc, owner_dealloc},
        {Py_tp_vectorcall, holder_called}, {0, NULL}};
    static PyType_Slot finalize[] = {
        {Py_tp_new, owner_new}, {Py_tp_finalize, owner_finalize}, {0, NULL}};
    static PyType_Spec specs[] = {
        {"_values.Closer", sizeof(OwnerObject), 0,
         Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE, both},
        {"_values.Holder", sizeof(OwnerObject), 0,
         Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE, dealloc},
        {"_values.Ender", sizeof(OwnerObject), 0,
         Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE, finalize}};
    for (int i = 0; i < 3; i++) {
        PyObject *t = PyType_FromSpec(&specs[i]);
        if (t == NULL || PyModule_AddType(m, (PyTypeObject *)t) < 0) {
            return -1;
        }
        Py_DECREF(t);
    }
    return 0;
}

/* Objects of a type made from a spec that keeps the last few to use again,
 * as multidict's do, and one that lives in memory of the extension's own. */
typedef struct {
    PyObject_HEAD
    long n;
    PyObject *weak;
} spare;

static PyTypeObject *Spare, *Alone;
static PyObject *spares[4];
static int n_spares;

static PyObject *
spare_make(PyTypeObject *type, long n)
{
    spare *o;
    if (type == Alone) {
        o = PyMem_Calloc(1, sizeof(spare));
        if (o != NULL) {
            (void)PyObject_Init((PyObject *)o, type);
        }
    }
    else if (n_spares > 0) {
        o = (spare *)PyObject_Init(spares[--n_spares], type);
    }
    else {
        o = PyObject_GC_New(spare, type);
    }
    if (o == NULL) {
        return PyErr_NoMemory();
    }
    o->n = n;
    o->weak = NULL;
    if (type == Spare) {
        PyObject_GC_Track(o);
    }
    return (PyObject *)o;
}

static void
spare_dealloc(PyObject *o)
{
    PyTypeObject *type = Py_TYPE(o);
    if (type == Alone) {
        PyMem_Free(o);
    }
    else {
        PyObject_GC_UnTrack(o);
        PyObject_ClearWeakRefs(o);
        if (n_spares < 4) {
            spares[n_spares++] = o;
        }
        else {
            PyObject_GC_Del(o);
        }
    }
    Py_DECREF(type);
}

static int
spare_traverse(PyObject *o, visitproc visit, void *arg)
{
    Py_VISIT(Py_TYPE(o));
    return 0;
}

static int
spare_contains(PyObject *o, PyObject *key)
{
    long n = PyLong_AsLong(key);
    if (n == -1 && PyErr_Occurred()) {
        PyErr_Clear();
        return 0;
    }
    return n == ((spare *)o)->n;
}

static PyObject *
spare_call(PyObject *o, PyObject *args, PyObject *kwargs)
{
    return Py_BuildValue("(lO)", ((spare *)o)->n, args);
}

static PyObject *
spare_reversed(PyObject *o, PyObject *Py_UNUSED(none))
{
    PyObject *list = Py_BuildValue("[lii]", ((spare *)o)->n, 2, 1);
    PyObject *it = list ? PyObject_GetIter(list) : NULL;
    Py_XDECREF(list);
    return it;
}

static PyObject *
spare_fspath(PyObject *o, PyObject *Py_UNUSED(none))
{
    return PyUnicode_FromFormat("spare/%ld", ((spare *)o)->n);
}

static PyObject *
spare_enter(PyObject *o, PyObject *Py_UNUSED(none))
{
    return Py_NewRef(o);
}

static PyObject *
spare_exit(PyObject *o, PyObject *args)
{
    Py_RETURN_TRUE;
}

static PyMethodDef spare_methods[] = {
    {"__reversed__", spare_reversed, METH_NOARGS, NULL},
    {"__fspath__", spare_fspath, METH_NOARGS, NULL},
    {"__enter__", spare_enter, METH_NOARGS, NULL},
    {"__exit__", spare_exit, METH_VARARGS, NULL},
    {NULL, NULL, 0, NULL},
};

static PyMemberDef spare_members[] = {
    {"__weaklistoffset__", Py_T_PYSSIZET, offsetof(spare, weak), Py_READONLY, NULL},
    {"n", Py_T_LONG, offsetof(spare, n), 0, NULL},
    {NULL, 0, 0, 0, NULL},
};

static PyType_Slot spare_slots[] = {
    {Py_tp_dealloc, spare_dealloc},
    {Py_tp_traverse, spare_traverse},
    {Py_tp_methods, spare_methods},
    {Py_tp_members, spare_members},
    {Py_tp_call, spare_call},
    {Py_sq_contains, spare_contains},
    {0, NULL},
};

static PyType_Spec spare_spec = {
    "_values.Spare", sizeof(spare), 0, Py_TPFLAGS_DEFAULT | Py_TPFLAGS_HAVE_GC, spare_slots,
};

static PyType_Slot alone_slots[] = {
    {Py_tp_dealloc, spare_dealloc},
    {Py_tp_methods, spare_methods},
    {Py_tp_members, spare_members + 1},
    {Py_tp_call, spare_call},
    {Py_sq_contains, spare_contains},
    {0, NULL},
};

static PyType_Spec alone_spec = {
    "_values.Alone", sizeof(spare), 0, Py_TPFLAGS_DEFAULT, alone_slots,
};

/* spare(kind, n): one of either, and whether C finds `n` in it. */
static PyObject *
values_spare(PyObject *Py_UNUSED(m), PyObject *args)
{
    int alone;
    long n;
    if (!PyArg_ParseTuple(args, "pl", &alone, &n)) {
        return NULL;
    }
    PyObject *key = PyLong_FromLong(n);
    PyObject *o = key ? spare_make(alone ? Alone : Spare, n) : NULL;
    int found = o ? PySequence_Contains(o, key) : -1;
    Py_XDECREF(key);
    if (found < 0) {
        Py_XDECREF(o);
        return NULL;
    }
    return Py_BuildValue("(Ni)", o, found);
}

/* ---- Full: a type from a spec with every slot that C calls for an operation ---- */

static PyTypeObject *Full;

static PyObject *
full_new(PyTypeObject *type, PyObject *args, PyObject *Py_UNUSED(kwds))
{
    long n;
    if (!PyArg_ParseTuple(args, "l", &n)) {
        return NULL;
    }
    spare *o = (spare *)type->tp_alloc(type, 0);
    if (o != NULL) {
        o->n = n;
    }
    return (PyObject *)o;
}

static void
full_dealloc(PyObject *o)
{
    PyTypeObject *type = Py_TYPE(o);
    type->tp_free(o);
    Py_DECREF(type);
}

static PyObject *
full_get(PyObject *o, PyObject *key)
{
    if (key == Py_None) {
        PyErr_SetString(PyExc_KeyError, "none");
        return NULL;
    }
    return Py_BuildValue("(slO)", "get", ((spare *)o)->n, key);
}

static int
full_set(PyObject *o, PyObject *key, PyObject *v)
{
    if (v == NULL) {
        PyErr_SetString(PyExc_TypeError, "not to be deleted");
        return -1;
    }
    long n = PyLong_AsLong(v);
    if (n == -1 && PyErr_Occurred()) {
        return -1;
    }
    ((spare *)o)->n = n;
    return 0;
}

static Py_ssize_t
full_len(PyObject *o)
{
    long n = ((spare *)o)->n;
    if (n < 0) {
        PyErr_SetString(PyExc_ValueError, "less than nothing");
        return -1;
    }
    return n;
}

static int
full_true(PyObject *o)
{
    return ((spare *)o)->n != 3;
}

static Py_hash_t
full_hash(PyObject *o)
{
    return ((spare *)o)->n + 1000;
}

static PyObject *
full_repr(PyObject *o)
{
    return PyUnicode_FromFormat("Full(%ld)", ((spare *)o)->n);
}

static PyObject *
full_str(PyObject *o)
{
    return PyUnicode_FromFormat("full %ld", ((spare *)o)->n);
}

static PyObject *
full_iter(PyObject *o)
{
    PyObject *t = Py_BuildValue("(ll)", ((spare *)o)->n, 5L), *it = t ? PyObject_GetIter(t) : NULL;
    Py_XDECREF(t);
    return it;
}

/* Says which side it was asked for, and declines a list. */
static PyObject *
full_add(PyObject *a, PyObject *b)
{
    if (PyList_Check(a) || PyList_Check(b)) {
        Py_RETURN_NOTIMPLEMENTED;
    }
    int left = PyObject_TypeCheck(a, Full);
    return Py_BuildValue("(sO)", left ? "left" : "right", left ? b : a);
}

static PyType_Slot full_slots[] = {
    {Py_tp_new, full_new},
    {Py_tp_dealloc, full_dealloc},
    {Py_mp_subscript, full_get},
    {Py_mp_ass_subscript, full_set},
    {Py_mp_length, full_len},
    {Py_sq_contains, spare_contains},
    {Py_nb_bool, full_true},
    {Py_nb_add, full_add},
    {Py_tp_hash, full_hash},
    {Py_tp_repr, full_repr},
    {Py_tp_str, full_str},
    {Py_tp_iter, full_iter},
    {0, NULL},
};

static PyType_Spec full_spec = {
    "_values.Full", sizeof(spare), 0, Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE, full_slots,
};

static PyMethodDef *values_table(void);

/* A string with what the macros say of its form, so that one that isn't in
 * the narrowest is found; anything else as it is. */
static PyObject *
text_form(PyObject *text)
{
    if (text == NULL || !PyUnicode_CheckExact(text)) return text;
    return Py_BuildValue("(Niin)", text, (int)PyUnicode_KIND(text), (int)PyUnicode_IS_ASCII(text),
                         PyUnicode_GET_LENGTH(text));
}

/* chars(name, a, b, c, i, j, k): the function of strings `name`. */
static PyObject *
values_chars(PyObject *Py_UNUSED(m), PyObject *args)
{
    const char *name;
    PyObject *a, *b = Py_None, *c = Py_None;
    Py_ssize_t i = 0, j = PY_SSIZE_T_MAX;
    int k = 1;
    if (!PyArg_ParseTuple(args, "sO|OOnni", &name, &a, &b, &c, &i, &j, &k)) return NULL;
#define IS(s) (strcmp(name, s) == 0)
#define COUNT(e, bad) do { Py_ssize_t r = (e); return r == (bad) && PyErr_Occurred() ? NULL : PyLong_FromSsize_t(r); } while (0)
    if (IS("substring")) return text_form(PyUnicode_Substring(a, i, j));
    if (IS("concat")) return text_form(PyUnicode_Concat(a, b));
    if (IS("append")) {
        PyObject *left = Py_NewRef(a);
        PyUnicode_Append(&left, b);
        return text_form(left);
    }
    if (IS("from_object")) return text_form(PyUnicode_FromObject(a));
    if (IS("item")) return text_form(PySequence_GetItem(a, i));
    if (IS("bytes_item")) return PySequence_GetItem(a, i);
    if (IS("compare")) COUNT(PyUnicode_Compare(a, b), -1);
    if (IS("rich")) return PyUnicode_RichCompare(a, b, k);
    if (IS("with_ascii")) COUNT(PyUnicode_CompareWithASCIIString(a, PyBytes_AS_STRING(b)), -2);
    if (IS("equal_utf8")) COUNT(PyUnicode_EqualToUTF8(a, PyBytes_AS_STRING(b)), -1);
    if (IS("equal_utf8_n")) COUNT(PyUnicode_EqualToUTF8AndSize(a, PyBytes_AS_STRING(b), PyBytes_GET_SIZE(b)), -1);
    if (IS("contains")) COUNT(PyUnicode_Contains(a, b), -1);
    if (IS("identifier")) COUNT(PyUnicode_IsIdentifier(a), -1);
    if (IS("find")) COUNT(PyUnicode_Find(a, b, i, j, k), -2);
    if (IS("find_char")) COUNT(PyUnicode_FindChar(a, PyUnicode_READ_CHAR(b, 0), i, j, k), -2);
    if (IS("tailmatch")) COUNT(PyUnicode_Tailmatch(a, b, i, j, k), -1);
    if (IS("count")) COUNT(PyUnicode_Count(a, b, i, j), -1);
    if (IS("split")) return PyUnicode_Split(a, b == Py_None ? NULL : b, i);
    if (IS("rsplit")) return PyUnicode_RSplit(a, b == Py_None ? NULL : b, i);
    if (IS("splitlines")) return PyUnicode_Splitlines(a, k);
    if (IS("partition")) return k > 0 ? PyUnicode_Partition(a, b) : PyUnicode_RPartition(a, b);
    if (IS("join")) return text_form(PyUnicode_Join(a == Py_None ? NULL : a, b));
    if (IS("replace")) return text_form(PyUnicode_Replace(a, b, c, i));
    /* The characters of `a` as units of `k` bytes, and a string of those. */
    if (IS("units")) {
        Py_ssize_t n = PyUnicode_GET_LENGTH(a), at;
        char *room = PyMem_Malloc((n + 1) * k + 1), *data = room + i;
        PyObject *made;
        for (at = 0; at < n; at++) {
            Py_UCS4 u = PyUnicode_READ_CHAR(a, at);
            Py_UCS2 u2 = (Py_UCS2)u;
            Py_UCS1 u1 = (Py_UCS1)u;
            memcpy(data + at * k, k == 4 ? (void *)&u : k == 2 ? (void *)&u2 : (void *)&u1, k);
        }
        made = PyUnicode_FromKindAndData(k, data, n);
        PyMem_Free(room);
        return text_form(made);
    }
    if (IS("bad_kind")) return PyUnicode_FromKindAndData(k, "abcd", i);
    if (IS("wide")) {
        wchar_t room[8];
        Py_ssize_t n, whole = PyUnicode_AsWideChar(a, NULL, 0);
        wmemset(room, L'~', 8);
        n = whole < 0 ? -1 : PyUnicode_AsWideChar(a, room, i);
        if (n < 0) return NULL;
        return Py_BuildValue("(nnN)", whole, n, PyUnicode_FromWideChar(room, 8));
    }
    if (IS("ucs4")) {
        Py_UCS4 room[8], *copy;
        PyObject *one;
        memset(room, 1, sizeof room);
        if (!PyUnicode_AsUCS4(a, room, i, k)) return NULL;
        copy = PyUnicode_AsUCS4Copy(a);
        one = PyUnicode_FromKindAndData(4, copy, PyUnicode_GET_LENGTH(a) + 1);
        PyMem_Free(copy);
        return Py_BuildValue("(NN)", PyUnicode_FromKindAndData(4, room, i), one);
    }
    /* A new string as wide as `a`, `j` long, with `b` copied to it at `i`, and
     * the rest filled with the first character of `c`. */
    if (IS("write")) {
        PyObject *made = PyUnicode_New(j, PyUnicode_MAX_CHAR_VALUE(a));
        Py_ssize_t n = PyUnicode_Fill(made, 0, j, PyUnicode_READ_CHAR(c, 0)), copied;
        copied = n < 0 ? -1 : PyUnicode_CopyCharacters(made, i, b, 0, k);
        if (copied < 0) { Py_DECREF(made); return NULL; }
        return Py_BuildValue("(nnN)", n, copied, made);
    }
    /* `b` copied into `a`, which others have, and over it. */
    if (IS("copy_into")) COUNT(PyUnicode_CopyCharacters(a, 0, b, i, 1), -1);
    if (IS("fill_into")) COUNT(PyUnicode_Fill(a, i, 1, 'x'), -1);
    if (IS("resize")) {
        PyObject *made = PyUnicode_New(PyUnicode_GET_LENGTH(a), PyUnicode_MAX_CHAR_VALUE(a));
        if (PyUnicode_CopyCharacters(made, 0, a, 0, PyUnicode_GET_LENGTH(a)) < 0
            || PyUnicode_Resize(&made, i) < 0) return NULL;
        if (i > PyUnicode_GET_LENGTH(a))
            PyUnicode_Fill(made, PyUnicode_GET_LENGTH(a), i, '.');
        return made;
    }
    /* A slice of `a` that is hashed, compared, and a key before the program
     * has it. */
    if (IS("used")) {
        PyObject *part = PyUnicode_Substring(a, i, j), *d, *found;
        if (part == NULL || (d = PyDict_New()) == NULL) return NULL;
        if (PyObject_Hash(part) != PyObject_Hash(b) || PyDict_SetItem(d, part, Py_True) < 0
            || !PyUnicode_Equal(part, b) || PyObject_RichCompareBool(part, b, Py_EQ) != 1)
            return PyErr_Format(PyExc_AssertionError, "%R isn't %R", part, b);
        found = Py_XNewRef(PyDict_GetItem(d, b));
        return Py_BuildValue("(NNOO)", d, found, part, part);
    }
    /* A tuple of the items of the list `a`, by each of the ways there are. */
    if (IS("tuples")) {
        Py_ssize_t n = PyList_GET_SIZE(a), at;
        PyObject *made = PyTuple_New(n), *other, *part;
        for (at = 0; at < n; at++) PyTuple_SET_ITEM(made, at, Py_NewRef(PyList_GET_ITEM(a, at)));
        other = PySequence_Tuple(a);
        part = PyTuple_GetSlice(other, 1, n);
        return Py_BuildValue("(NNNN)", made, other, part, PyList_AsTuple(a));
    }
#undef COUNT
#undef IS
    return PyErr_Format(PyExc_ValueError, "no %s", name);
}

/* shared(name, a, b, c, i, j): strings and bytes that C makes, keeps, and
 * writes in, which are the program's as well. */
static PyObject *
values_shared(PyObject *Py_UNUSED(m), PyObject *args)
{
    static PyObject *kept;
    const char *name;
    PyObject *a = Py_None, *b = Py_None, *c = Py_None;
    Py_ssize_t i = 0, j = 0, at;
    if (!PyArg_ParseTuple(args, "s|OOOnn", &name, &a, &b, &c, &i, &j)) return NULL;
#define IS(s) (strcmp(name, s) == 0)
    /* A pointer that is kept, and whether another is the same one. */
    if (IS("keep")) {
        PyObject *old = kept;
        kept = Py_NewRef(a);
        Py_XDECREF(old);
        Py_RETURN_NONE;
    }
    if (IS("is_kept")) return PyBool_FromLong(a == kept);
    if (IS("drop")) {
        Py_CLEAR(kept);
        Py_RETURN_NONE;
    }
    if (IS("kept")) return Py_NewRef(kept);
    /* `i` references taken, `b` called, and they're given back. */
    if (IS("refs")) {
        Py_ssize_t had = Py_REFCNT(a);
        for (at = 0; at < i; at++) Py_INCREF(a);
        PyObject *said = PyObject_CallOneArg(b, a);
        Py_ssize_t have = Py_REFCNT(a);
        for (at = 0; at < i; at++) Py_DECREF(a);
        return said ? Py_BuildValue("(Nnn)", said, have - had, had - Py_REFCNT(a)) : NULL;
    }
    /* What the struct has as its hash. */
    if (IS("hash_word")) {
        if (PyBytes_CheckExact(a)) return PyLong_FromSsize_t(PyObject_Hash(a));
        return PyLong_FromSsize_t(((PyASCIIObject *)a)->hash);
    }
    /* A string of the bytes `a`, a character at a time, `b` being called with
     * what there is of it at the place `i`. */
    if (IS("written")) {
        Py_ssize_t n = PyBytes_GET_SIZE(a);
        PyObject *made = PyUnicode_New(n, 127);
        if (made == NULL) return NULL;
        memset(PyUnicode_DATA(made), '-', n);
        for (at = 0; at < n; at++) {
            if (at == i && b != Py_None) {
                PyObject *said = PyObject_CallFunction(b, "O", made);
                if (said == NULL) return NULL;
                Py_DECREF(said);
            }
            PyUnicode_1BYTE_DATA(made)[at] = (Py_UCS1)PyBytes_AS_STRING(a)[at];
        }
        return made;
    }
    /* The same of `bytes`. */
    if (IS("written_bytes")) {
        Py_ssize_t n = PyBytes_GET_SIZE(a);
        PyObject *made = PyBytes_FromStringAndSize(NULL, n);
        if (made == NULL) return NULL;
        memcpy(PyBytes_AS_STRING(made), PyBytes_AS_STRING(a), n);
        if (PyBytes_AS_STRING(made)[n] != 0) return PyErr_Format(PyExc_AssertionError, "no zero");
        return made;
    }
    /* A copy of `a` made `i` long, then `j`, with '+' in what is new; and, if
     * `b` is true, another reference to it, which keeps what it was. */
    if (IS("resized")) {
        Py_ssize_t n = PyUnicode_GET_LENGTH(a), sizes[2] = {i, j};
        PyObject *made = PyUnicode_New(n, 127), *was = NULL;
        memcpy(PyUnicode_DATA(made), PyUnicode_DATA(a), n);
        for (int k = 0; k < 2; k++) {
            if (b == Py_True && k == 0) was = Py_NewRef(made);
            if (PyUnicode_Resize(&made, sizes[k]) < 0) return NULL;
            for (at = n; at < sizes[k]; at++) PyUnicode_WRITE(PyUnicode_1BYTE_KIND, PyUnicode_DATA(made), at, '+');
            n = sizes[k];
            if (PyUnicode_GET_LENGTH(made) != n || PyUnicode_1BYTE_DATA(made)[n] != 0)
                return PyErr_Format(PyExc_AssertionError, "no zero at %zd", n);
        }
        return Py_BuildValue("(NN)", made, was ? was : Py_NewRef(Py_None));
    }
    if (IS("resized_bytes")) {
        Py_ssize_t n = PyBytes_GET_SIZE(a), sizes[2] = {i, j};
        PyObject *made = PyBytes_FromStringAndSize(PyBytes_AS_STRING(a), n);
        for (int k = 0; k < 2; k++) {
            if (_PyBytes_Resize(&made, sizes[k]) < 0) return NULL;
            for (at = n; at < sizes[k]; at++) PyBytes_AS_STRING(made)[at] = '+';
            n = sizes[k];
            if (PyBytes_GET_SIZE(made) != n || PyBytes_AS_STRING(made)[n] != 0)
                return PyErr_Format(PyExc_AssertionError, "no zero at %zd", n);
        }
        return made;
    }
    /* `b` appended to a copy of `a`, `i` times; what there was after half of
     * them is kept if `c` is true. */
    if (IS("appended")) {
        PyObject *made, *half = Py_NewRef(Py_None);
        int text = PyUnicode_Check(a);
        made = text ? PyUnicode_Substring(a, 0, PyUnicode_GET_LENGTH(a))
                    : PyBytes_FromStringAndSize(PyBytes_AS_STRING(a), PyBytes_GET_SIZE(a));
        for (at = 0; at < i && made; at++) {
            if (at == i / 2 && c == Py_True) Py_SETREF(half, Py_NewRef(made));
            if (text) PyUnicode_Append(&made, b);
            else PyBytes_Concat(&made, b);
        }
        return made ? Py_BuildValue("(NN)", made, half) : NULL;
    }
    /* Whether what the dictionary `a` lends for the key `b` is `c`. */
    if (IS("lends")) {
        PyObject *key, *value;
        Py_ssize_t pos = 0;
        int all = PyDict_GetItem(a, b) == c && PyDict_GetItemWithError(a, b) == c;
        while (PyDict_Next(a, &pos, &key, &value)) {
            if (PyObject_RichCompareBool(key, b, Py_EQ) == 1) all += 2 * (value == c);
        }
        return PyLong_FromLong(all);
    }
    /* Whether the string that C interns by the text of `a` is `b`. */
    if (IS("interned")) {
        PyObject *one = PyUnicode_InternFromString(PyUnicode_AsUTF8(a));
        PyObject *two = PyUnicode_InternFromString(PyUnicode_AsUTF8(a));
        int same = (one == two) + 2 * (one == b);
        Py_DECREF(one);
        Py_DECREF(two);
        return PyLong_FromLong(same);
    }
    /* Too long for any memory. */
    if (IS("endless")) return i ? PyBytes_FromStringAndSize(NULL, PY_SSIZE_T_MAX - 64) : PyUnicode_New(PY_SSIZE_T_MAX - 64, 127);
    /* The text where it is, for as long as the string is. */
    if (IS("where")) {
        if (PyBytes_Check(a)) return PyBool_FromLong(PyBytes_AsString(a) == PyBytes_AsString(a));
        return PyBool_FromLong(PyUnicode_AsUTF8(a) == PyUnicode_AsUTF8(a)
                               && (!PyUnicode_IS_ASCII(a) || PyUnicode_AsUTF8(a) == PyUnicode_DATA(a)));
    }
#undef IS
    return PyErr_Format(PyExc_ValueError, "no %s", name);
}

/* seq(name, a, ...): the function of the API for it, on lists, tuples, and
 * whatever else is given. Numbers are indexes. */
static PyObject *
values_seq(PyObject *Py_UNUSED(m), PyObject *const *args, Py_ssize_t n)
{
    const char *name = PyUnicode_AsUTF8(args[0]);
    PyObject *a = args[1], *b = n > 2 ? args[2] : NULL, *c = n > 3 ? args[3] : NULL;
    PyObject *d = n > 4 ? args[4] : NULL;
    Py_ssize_t i = b && PyLong_CheckExact(b) ? PyLong_AsSsize_t(b) : 0;
    Py_ssize_t j = c && PyLong_CheckExact(c) ? PyLong_AsSsize_t(c) : 0;
#define IS(s) (strcmp(name, s) == 0)
#define ANSWER(e) do { i = (e); return i == -1 && PyErr_Occurred() ? NULL : PyLong_FromSsize_t(i); } while (0)
    /* A list or a tuple that C made: the items of `a`. */
    if (IS("list_of") || IS("tuple_of")) {
        int list = IS("list_of");
        PyObject *items = PySequence_Fast(a, "no items"), *made;
        if (items == NULL) return NULL;
        n = PySequence_Fast_GET_SIZE(items);
        made = list ? PyList_New(n) : PyTuple_New(n);
        for (i = 0; made && i < n; i++) {
            PyObject *item = Py_NewRef(PySequence_Fast_GET_ITEM(items, i));
            if (list) PyList_SET_ITEM(made, i, item); else PyTuple_SET_ITEM(made, i, item);
        }
        Py_DECREF(items);
        return made;
    }
    /* What the macros see of the list `a`. */
    if (IS("items")) {
        PyObject *t = PyTuple_New(PyList_GET_SIZE(a));
        for (i = 0; t && i < PyList_GET_SIZE(a); i++)
            PyTuple_SET_ITEM(t, i, Py_NewRef(PyList_GET_ITEM(a, i)));
        return t;
    }
    /* Calls `a` `i` times and lets go of what it returns, alone or in a
     * container of the kind `j`. */
    if (IS("over")) {
        Py_ssize_t k;
        for (k = 0; k < i; k++) {
            PyObject *at = PyLong_FromSsize_t(k), *r = PyObject_CallOneArg(a, at), *box = NULL;
            Py_DECREF(at);
            if (r == NULL) return NULL;
            if (j == 1 && (box = PyList_New(1))) PyList_SET_ITEM(box, 0, Py_NewRef(r));
            if (j == 2 && (box = PyTuple_New(1))) PyTuple_SET_ITEM(box, 0, Py_NewRef(r));
            if (j == 3 && (box = PySet_New(NULL))) PySet_Add(box, r);
            if (j == 4 && (box = PyDict_New())) PyDict_SetItemString(box, "k", r);
            Py_DECREF(r);
            Py_XDECREF(box);
        }
        Py_RETURN_NONE;
    }
    /* A list of `i` lists of `j` items, whose items are written by macros
     * before each of six calls of `a` with it: what the macros see after
     * each. (With `d`, every list is in one more.) */
    if (IS("rows")) {
        PyObject *rows = PyList_New(i), *seen = PyList_New(0);
        Py_ssize_t k, r, c;
        for (r = 0; r < i; r++) {
            PyObject *row = PyList_New(j);
            for (c = 0; c < j; c++) PyList_SET_ITEM(row, c, Py_NewRef(Py_None));
            if (d) row = Py_BuildValue("[N]", row);
            PyList_SET_ITEM(rows, r, row);
        }
        for (k = 0; k < 6; k++) {
            PyObject *got, *view;
            for (r = 0; r < i; r++) {
                PyObject *row = PyList_GET_ITEM(rows, r);
                if (d) row = PyList_GET_ITEM(row, 0);
                for (c = 0; c < j; c++) {
                    PyObject *old = PyList_GET_ITEM(row, c);
                    PyList_SET_ITEM(row, c, PyLong_FromSsize_t(k * 1000 + r * 100 + c));
                    Py_DECREF(old);
                }
            }
            got = PyObject_CallOneArg(a, rows);
            if (got == NULL) return NULL;
            Py_DECREF(got);
            view = PyTuple_New(PyList_GET_SIZE(rows));
            for (r = 0; r < PyList_GET_SIZE(rows); r++) {
                PyObject *row = PyList_GET_ITEM(rows, r), *t;
                if (d) row = PyList_GET_ITEM(row, 0);
                t = PyTuple_New(PyList_GET_SIZE(row));
                for (c = 0; c < PyList_GET_SIZE(row); c++)
                    PyTuple_SET_ITEM(t, c, Py_NewRef(PyList_GET_ITEM(row, c)));
                PyTuple_SET_ITEM(view, r, t);
            }
            PyList_Append(seen, view);
            Py_DECREF(view);
        }
        return Py_BuildValue("(NN)", rows, seen);
    }
    /* A list of `i` lists, all of which have it in them. */
    if (IS("rings")) {
        PyObject *ring = PyList_New(0);
        Py_ssize_t k;
        for (k = 0; k < i; k++) {
            PyObject *one = Py_BuildValue("[On]", ring, k);
            PyObject *got = PyObject_CallOneArg(a, one);
            if (got == NULL) return NULL;
            Py_DECREF(got);
            PyList_Append(ring, one);
            Py_DECREF(one);
        }
        return ring;
    }
    /* The class of `a`, by its struct. */
    if (IS("typed")) return Py_NewRef((PyObject *)Py_TYPE(a));
    /* What is written in the slot `i` of the list `a` as the macros write. */
    if (IS("slot")) {
        PyObject *old = PyList_GET_ITEM(a, i);
        PyList_SET_ITEM(a, i, Py_NewRef(d));
        Py_DECREF(old);
        Py_RETURN_NONE;
    }
    /* Whether C has `a` and `b`, two arguments, as one object. */
    if (IS("one")) {
        PyErr_Clear(); /* (An integer may be too large for `i`.) */
        return PyBool_FromLong(a == b);
    }
    /* Whether what `a[0]` holds, read twice, is one object, `a[1]`'s too. */
    if (IS("one_read")) {
        PyObject *x = PySequence_GetItem(a, 0), *y = PySequence_GetItem(a, 0), *z = PySequence_GetItem(a, 1);
        long same = (x == y) + 2 * (x == z);
        Py_XDECREF(x);
        Py_XDECREF(y);
        Py_XDECREF(z);
        return PyLong_FromLong(same);
    }
    /* The docstring of the module's function `a` is `b` from now on. */
    if (IS("doc")) {
        PyMethodDef *def = values_table();
        while (def->ml_name && !PyUnicode_EqualToUTF8(a, def->ml_name)) def++;
        def->ml_doc = b == Py_None ? NULL : strdup(PyUnicode_AsUTF8(b));
        Py_RETURN_NONE;
    }
    /* Lets go of what `a()` returns while it raises, and makes a list. */
    if (IS("over_raised")) {
        PyObject *r = PyObject_CallNoArgs(a);
        if (r == NULL) return NULL;
        PyErr_SetString(PyExc_KeyError, "mine");
        Py_DECREF(r);
        r = PyList_New(0);
        Py_XDECREF(r);
        return NULL;
    }
    if (IS("list_slice")) return PyList_GetSlice(a, i, j);
    if (IS("list_store")) ANSWER(PyList_SetSlice(a, i, j, d));
    if (IS("list_clear")) ANSWER(PyList_Clear(a));
    if (IS("list_extend")) ANSWER(PyList_Extend(a, b));
    if (IS("list_tuple")) return PyList_AsTuple(a);
    if (IS("list_reverse")) ANSWER(PyList_Reverse(a));
    if (IS("list")) return PySequence_List(a);
    if (IS("tuple")) return PySequence_Tuple(a);
    if (IS("concat")) return PySequence_Concat(a, b);
    if (IS("concat_in")) return PySequence_InPlaceConcat(a, b);
    if (IS("repeat")) return PySequence_Repeat(a, i);
    if (IS("repeat_in")) return PySequence_InPlaceRepeat(a, i);
    if (IS("slice")) return PySequence_GetSlice(a, i, j);
    if (IS("store")) ANSWER(PySequence_SetSlice(a, i, j, d));
    if (IS("delete")) ANSWER(PySequence_DelSlice(a, i, j));
    if (IS("del_item")) ANSWER(PySequence_DelItem(a, i));
    if (IS("del")) ANSWER(PyObject_DelItem(a, b));
    if (IS("count")) ANSWER(PySequence_Count(a, b));
    if (IS("index")) ANSWER(PySequence_Index(a, b));
    if (IS("in")) ANSWER(PySequence_Contains(a, b));
    if (IS("get")) return PyObject_GetItem(a, b);
    if (IS("set")) ANSWER(PyObject_SetItem(a, b, c));
    if (IS("add_in")) return PyNumber_InPlaceAdd(a, b);
    if (IS("mul_in")) return PyNumber_InPlaceMultiply(a, b);
    if (IS("or_in")) return PyNumber_InPlaceOr(a, b);
    if (IS("and_in")) return PyNumber_InPlaceAnd(a, b);
    if (IS("sub_in")) return PyNumber_InPlaceSubtract(a, b);
    if (IS("xor_in")) return PyNumber_InPlaceXor(a, b);
    if (IS("compare")) {
        PyObject *r = PyObject_RichCompare(a, b, (int)j);
        int same, truth;
        if (r == NULL) return NULL;
        truth = PyObject_IsTrue(r);
        same = PyObject_RichCompareBool(a, b, (int)j);
        if (same < 0) {
            Py_DECREF(r);
            return NULL;
        }
        return Py_BuildValue("(Ni)", r, same == truth);
    }
#undef ANSWER
#undef IS
    return PyErr_Format(PyExc_ValueError, "no %s", name);
}

/* op(name, a, b, c): what the function of the API for it answers. */
static PyObject *values_real(PyObject *m, PyObject *v);
static PyObject *values_loose(PyObject *m, PyObject *v);

static PyObject *
values_op(PyObject *Py_UNUSED(m), PyObject *const *args, Py_ssize_t n)
{
    const char *name = PyUnicode_AsUTF8(args[0]);
    PyObject *a = args[1], *b = n > 2 ? args[2] : NULL, *c = n > 3 ? args[3] : NULL;
    Py_ssize_t i;
#define IS(s) (strcmp(name, s) == 0)
#define ANSWER(e) do { i = (e); return i == -1 && PyErr_Occurred() ? NULL : PyLong_FromSsize_t(i); } while (0)
    if (IS("get")) return PyObject_GetItem(a, b);
    if (IS("set")) ANSWER(PyObject_SetItem(a, b, c));
    if (IS("in")) ANSWER(PySequence_Contains(a, b));
    if (IS("len")) ANSWER(PyObject_Size(a));
    if (IS("true")) ANSWER(PyObject_IsTrue(a));
    if (IS("hash")) ANSWER(PyObject_Hash(a));
    if (IS("str")) return PyObject_Str(a);
    if (IS("repr")) return PyObject_Repr(a);
    if (IS("iter")) return PyObject_GetIter(a);
    if (IS("add")) return PyNumber_Add(a, b);
    if (IS("long")) return Py_BuildValue("(NN)", PyLong_FromLong(PyLong_AsLong(a)),
                                         PyLong_FromLong(-7));
#undef ANSWER
#undef IS
    return PyErr_Format(PyExc_ValueError, "no %s", name);
}

/* ---- Functions that the stable ABI keeps, by the names that wheels compiled
 * with older headers call them ---- */

extern int _PyArg_ParseTuple_SizeT(PyObject *, const char *, ...);
extern int _PyArg_ParseTupleAndKeywords_SizeT(PyObject *, PyObject *, const char *,
                                              char **, ...);
extern PyObject *_Py_BuildValue_SizeT(const char *, ...);
extern PyObject *_PyObject_CallFunction_SizeT(PyObject *, const char *, ...);
extern PyObject *_PyObject_CallMethod_SizeT(PyObject *, const char *, const char *, ...);
extern int PyObject_AsReadBuffer(PyObject *, const void **, Py_ssize_t *);
extern int PyObject_AsWriteBuffer(PyObject *, void **, Py_ssize_t *);
extern int PyObject_CheckReadBuffer(PyObject *);

/* old(name, ...): what the function of that name gives. */
static PyObject *
values_old(PyObject *Py_UNUSED(m), PyObject *args)
{
    const char *name;
    PyObject *a = NULL, *b = NULL, *c = NULL, *result = NULL;
    if (!PyArg_ParseTuple(args, "s|OOO", &name, &a, &b, &c)) {
        return NULL;
    }
#define OLD(text) (strcmp(name, text) == 0)
    if (OLD("parse")) {
        const char *data;
        Py_ssize_t size;
        int i;
        if (!_PyArg_ParseTuple_SizeT(a, "is#:parse", &i, &data, &size)) {
            return NULL;
        }
        return _Py_BuildValue_SizeT("(ns#)", (Py_ssize_t)i + size, data, size);
    }
    if (OLD("keywords")) {
        static char *names[] = {"first", "second", NULL};
        int first, second = 5;
        if (!_PyArg_ParseTupleAndKeywords_SizeT(a, b, "i|i:keywords", names, &first,
                                                &second)) {
            return NULL;
        }
        return PyLong_FromLong(first * 100L + second);
    }
    if (OLD("call")) {
        return _PyObject_CallFunction_SizeT(a, "is#", 3, "abc", (Py_ssize_t)2);
    }
    if (OLD("method")) {
        return _PyObject_CallMethod_SizeT(a, "replace", "s#s#", "ab", (Py_ssize_t)1, "xyz",
                                          (Py_ssize_t)2);
    }
    if (OLD("read")) {
        const void *data;
        Py_ssize_t size;
        if (PyObject_AsReadBuffer(a, &data, &size) < 0) {
            return NULL;
        }
        return PyBytes_FromStringAndSize(data, size);
    }
    if (OLD("write")) {
        void *data;
        Py_ssize_t size;
        if (PyObject_AsWriteBuffer(a, &data, &size) < 0) {
            return NULL;
        }
        memset(data, 'w', (size_t)size);
        return Py_NewRef(a);
    }
    if (OLD("readable")) {
        return PyBool_FromLong(PyObject_CheckReadBuffer(a));
    }
    if (OLD("errno")) {
        errno = (int)PyLong_AsLong(b);
        return c ? PyErr_SetFromErrnoWithFilenameObjects(a, c, c) : PyErr_SetFromErrno(a);
    }
    if (OLD("errno_name")) {
        errno = ENOENT;
        return PyErr_SetFromErrnoWithFilename(a, "some.txt");
    }
    if (OLD("errno_object")) {
        errno = ENOENT;
        return PyErr_SetFromErrnoWithFilenameObject(a, b);
    }
    if (OLD("file")) {
        if (PyFile_WriteObject(b, a, 0) < 0 || PyFile_WriteString(" and ", a) < 0 ||
            PyFile_WriteObject(b, a, Py_PRINT_RAW) < 0) {
            return NULL;
        }
        Py_RETURN_NONE;
    }
    if (OLD("line")) {
        return PyFile_GetLine(a, (int)PyLong_AsLong(b));
    }
    if (OLD("cfunction")) {
        PyCFunction f = PyCFunction_GetFunction(a);
        if (f == NULL) {
            return NULL;
        }
        PyObject *self = PyCFunction_GetSelf(a);
        return Py_BuildValue("(NiO)", PyBool_FromLong(f == values_old),
                             PyCFunction_GetFlags(a), self ? self : Py_None);
    }
    if (OLD("interpreter")) {
        PyInterpreterState *it = PyThreadState_GetInterpreter(PyThreadState_Get());
        return PyBool_FromLong(it == PyInterpreterState_Get() &&
                               it == PyInterpreterState_Head() &&
                               PyInterpreterState_Next(it) == NULL);
    }
    if (OLD("collector")) {
        int before = PyGC_Disable(), off = PyGC_IsEnabled(), was = PyGC_Enable();
        return Py_BuildValue("(iiii)", before, off, was, PyGC_IsEnabled());
    }
    if (OLD("partition")) {
        return Py_BuildValue("(NN)", PyUnicode_Partition(a, b), PyUnicode_RPartition(a, b));
    }
    if (OLD("code")) {
        return PyCode_GetCode((PyCodeObject *)a);
    }
    if (OLD("sys")) {
        const char *key = PyUnicode_AsUTF8(a);
        return key && PySys_SetObject(key, b) == 0 ? Py_NewRef(Py_None) : NULL;
    }
    if (OLD("wide")) {
        Py_ssize_t size;
        wchar_t *text = PyUnicode_AsWideCharString(a, &size);
        if (text) {
            result = Py_BuildValue("(NN)", PyUnicode_FromWideChar(text, size),
                                   PyUnicode_FromWideChar(text, -1));
            PyMem_Free(text);
        }
        return result;
    }
#undef OLD
    return PyErr_Format(PyExc_ValueError, "no %s", name);
}

/* What `count` adds to, with nothing but one of the locks to keep threads
 * apart. */
static PyMutex mutex;
static PyThread_type_lock thread_lock;
static volatile long total;

/* count(kind, times): adds 1 so many times without the GIL, in steps that
 * another thread could spoil. */
static PyObject *
values_count(PyObject *Py_UNUSED(m), PyObject *args)
{
    int kind;
    long times;
    if (!PyArg_ParseTuple(args, "il", &kind, &times)) {
        return NULL;
    }
    if (thread_lock == NULL && (thread_lock = PyThread_allocate_lock()) == NULL) {
        return PyErr_NoMemory();
    }
    Py_BEGIN_ALLOW_THREADS
    for (long i = 0; i < times; i++) {
        if (kind) {
            PyMutex_Lock(&mutex);
        } else {
            PyThread_acquire_lock(thread_lock, WAIT_LOCK);
        }
        long before = total;
        for (volatile int spin = 0; spin < 20; spin++) {
        }
        total = before + 1;
        if (kind) {
            PyMutex_Unlock(&mutex);
        } else {
            PyThread_release_lock(thread_lock);
        }
    }
    Py_END_ALLOW_THREADS
    return PyLong_FromLong(total);
}

/* The list that `start` made or `hold` was given, for Python. */
static PyObject *
values_held(PyObject *Py_UNUSED(m), PyObject *Py_UNUSED(none))
{
    return Py_XNewRef(growing);
}

static int
add_spares(PyObject *m)
{
    Spare = (PyTypeObject *)PyType_FromSpec(&spare_spec);
    Alone = (PyTypeObject *)PyType_FromSpec(&alone_spec);
    Full = (PyTypeObject *)PyType_FromSpec(&full_spec);
    return Spare == NULL || Alone == NULL || Full == NULL ||
                   PyModule_AddObjectRef(m, "Full", (PyObject *)Full) < 0
               ? -1
               : 0;
}

/* pop_last(l): `l.pop()` as mypyc has it, a copy of CPython's that resizes
 * the list's items itself. */
static PyObject *
values_pop_last(PyObject *Py_UNUSED(m), PyObject *arg)
{
    PyListObject *l = (PyListObject *)arg;
    if (!PyList_Check(arg) || Py_SIZE(l) == 0) {
        PyErr_SetString(PyExc_IndexError, "pop from empty list");
        return NULL;
    }
    Py_ssize_t left = Py_SIZE(l) - 1;
    PyObject *v = l->ob_item[left];
    if (left < l->allocated >> 1) {
        Py_ssize_t room = left == 0 ? 0 : left + (left >> 3) + (left < 9 ? 3 : 6);
        PyObject **items = PyMem_Realloc(l->ob_item, (size_t)room * sizeof(PyObject *));
        if (items == NULL) {
            return PyErr_NoMemory();
        }
        l->ob_item = items;
        l->allocated = room;
    }
    Py_SET_SIZE(l, left);
    return v;
}

/* dict_view(d, kind): a view as mypyc makes one, by hand. */
static PyObject *
values_dict_view(PyObject *Py_UNUSED(m), PyObject *args)
{
    typedef struct { PyObject_HEAD PyObject *dv_dict; } View;
    PyObject *d;
    int kind;
    if (!PyArg_ParseTuple(args, "O!i", &PyDict_Type, &d, &kind)) {
        return NULL;
    }
    View *view = PyObject_GC_New(View, kind == 0   ? &PyDictKeys_Type
                                       : kind == 1 ? &PyDictValues_Type
                                                   : &PyDictItems_Type);
    if (view == NULL) {
        return NULL;
    }
    view->dv_dict = Py_NewRef(d);
    PyObject_GC_Track(view);
    return (PyObject *)view;
}

/* A generated class lists its slots' functions among its methods too, some
 * with flags that they don't go by: the slot's wrapper is what counts, except
 * for a method with METH_COEXIST. */
static int
generated_init(PyObject *Py_UNUSED(self), PyObject *Py_UNUSED(args), PyObject *Py_UNUSED(kw))
{
    return 0;
}

static PyObject *
generated_call(PyObject *Py_UNUSED(self), PyObject *Py_UNUSED(args), PyObject *Py_UNUSED(kw))
{
    return PyUnicode_FromString("slot");
}

static PyObject *
generated_str(PyObject *Py_UNUSED(self))
{
    return PyUnicode_FromString("slot");
}

static PyObject *
generated_method(PyObject *Py_UNUSED(self), PyObject *Py_UNUSED(arg))
{
    return PyUnicode_FromString("method");
}

static PyMethodDef generated_methods[] = {
    {"__init__", FAST(generated_method), METH_FASTCALL | METH_KEYWORDS, NULL},
    {"__call__", generated_method, METH_NOARGS, NULL},
    {"__str__", generated_method, METH_NOARGS | METH_COEXIST, NULL},
    {"other", generated_method, METH_NOARGS, NULL},
    {NULL, NULL, 0, NULL},
};

/* make_class(name, orig_bases, bases, give_up): a class made as mypyc makes
 * its generic ones: allocated, given __orig_bases__ and only then readied.
 * With give_up it's released before that. */
static PyObject *
values_make_class(PyObject *Py_UNUSED(m), PyObject *args)
{
    PyObject *name, *orig_bases, *bases;
    int give_up;
    if (!PyArg_ParseTuple(args, "UO!O!p", &name, &PyTuple_Type, &orig_bases, &PyTuple_Type,
                          &bases, &give_up)) {
        return NULL;
    }
    PyHeapTypeObject *t = (PyHeapTypeObject *)PyType_GenericAlloc(&PyType_Type, 0);
    if (t == NULL) {
        return NULL;
    }
    PyTypeObject *type = &t->ht_type;
    type->tp_name = "_values.Generated";
    type->tp_init = generated_init;
    type->tp_call = generated_call;
    type->tp_str = generated_str;
    type->tp_methods = generated_methods;
    type->tp_basicsize = sizeof(PyObject) + 2 * sizeof(PyObject *);
    type->tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_HEAPTYPE | Py_TPFLAGS_BASETYPE;
    if (PyObject_SetAttrString((PyObject *)t, "__orig_bases__", orig_bases) < 0 ||
        PyObject_SetAttrString((PyObject *)t, "gone", Py_None) < 0 ||
        PyObject_DelAttrString((PyObject *)t, "gone") < 0) {
        Py_DECREF(t);
        return NULL;
    }
    type->tp_base = (PyTypeObject *)Py_NewRef(PyTuple_GET_ITEM(bases, 0));
    type->tp_bases = Py_NewRef(bases);
    t->ht_name = Py_NewRef(name);
    t->ht_qualname = Py_NewRef(name);
    if (give_up) {
        Py_DECREF(t);
        Py_RETURN_NONE;
    }
    if (PyType_Ready(type) < 0 ||
        PyObject_SetAttrString((PyObject *)t, "__module__", name) < 0) {
        Py_DECREF(t);
        return NULL;
    }
    return (PyObject *)t;
}

/* slot(name, o, *args): the slot of `o`'s type, read from its struct and
 * called as generated C does; None for an empty one. */
static PyObject *
values_slot(PyObject *Py_UNUSED(m), PyObject *args)
{
    const char *name;
    PyObject *o, *a = NULL, *b = NULL;
    if (!PyArg_ParseTuple(args, "sO|OO", &name, &o, &a, &b)) {
        return NULL;
    }
    PyTypeObject *t = Py_TYPE(o);
    PyNumberMethods *nb = t->tp_as_number;
    PyMappingMethods *mp = t->tp_as_mapping;
    Py_ssize_t n = -1;
    if (!strcmp(name, "init") && t->tp_init) {
        n = t->tp_init(o, a, b == Py_None ? NULL : b);
    }
    else if (!strcmp(name, "len") && mp && mp->mp_length) {
        n = mp->mp_length(o);
    }
    else if (!strcmp(name, "hash") && t->tp_hash) {
        n = t->tp_hash(o);
    }
    else if (!strcmp(name, "store") && mp && mp->mp_ass_subscript) {
        n = mp->mp_ass_subscript(o, a, b);
    }
    else if (!strcmp(name, "repr") && t->tp_repr) {
        return t->tp_repr(o);
    }
    else if (!strcmp(name, "str") && t->tp_str) {
        return t->tp_str(o);
    }
    else if (!strcmp(name, "iter") && t->tp_iter) {
        return t->tp_iter(o);
    }
    else if (!strcmp(name, "call") && t->tp_call) {
        return t->tp_call(o, a, b == Py_None ? NULL : b);
    }
    else if (!strcmp(name, "item") && mp && mp->mp_subscript) {
        return mp->mp_subscript(o, a);
    }
    else if (!strcmp(name, "eq") && t->tp_richcompare) {
        return t->tp_richcompare(o, a, Py_EQ);
    }
    else if (!strcmp(name, "add") && nb && nb->nb_add) {
        return nb->nb_add(o, a);
    }
    else if (!strcmp(name, "neg") && nb && nb->nb_negative) {
        return nb->nb_negative(o);
    }
    else {
        Py_RETURN_NONE;
    }
    return n == -1 && PyErr_Occurred() ? NULL : PyLong_FromSsize_t(n);
}

/* send(it, value): (status, result) of PyIter_Send. */
static PyObject *
values_send(PyObject *Py_UNUSED(m), PyObject *args)
{
    PyObject *it, *value, *result = NULL;
    if (!PyArg_ParseTuple(args, "OO", &it, &value)) {
        return NULL;
    }
    PySendResult r = PyIter_Send(it, value, &result);
    return r == PYGEN_ERROR ? NULL : Py_BuildValue("iN", (int)r, result);
}

/* resized(items, size): a tuple of the list's items, changed to `size` as
 * C may until it hands the tuple on. The empty one lasts for ever: nobody
 * needs a reference to it. */
static PyObject *
values_resized(PyObject *Py_UNUSED(m), PyObject *args)
{
    PyObject *items, *t, *none = PyTuple_New(0);
    Py_ssize_t size;
    if (!PyArg_ParseTuple(args, "O!n", &PyList_Type, &items, &size)) {
        return NULL;
    }
    for (int i = 0; i < 10; i++) {
        Py_DECREF(none);
    }
    if ((t = PyList_AsTuple(items)) == NULL || _PyTuple_Resize(&t, size) < 0) {
        return NULL;
    }
    if (size == 0 && t != none) {
        PyErr_SetString(PyExc_AssertionError, "another empty tuple");
        return NULL;
    }
    for (Py_ssize_t i = PyList_GET_SIZE(items); i < size; i++) {
        PyTuple_SET_ITEM(t, i, Py_NewRef(items));
    }
    return t;
}

/* The three ways to a complex number's parts, each its own error. */
static PyObject *
values_parts(PyObject *m, PyObject *v)
{
    Py_complex z = PyComplex_AsCComplex(v);
    double re, im;

    (void)m;
    if (z.real == -1.0 && PyErr_Occurred()) {
        PyErr_Clear();
        re = PyComplex_RealAsDouble(v);
        if (re != -1.0 || !PyErr_Occurred()) {
            PyErr_SetString(PyExc_AssertionError, "no error for the real part");
            return NULL;
        }
        PyErr_Clear();
        im = PyComplex_ImagAsDouble(v);
        if (im != -1.0 || !PyErr_Occurred()) {
            PyErr_SetString(PyExc_AssertionError, "no error for the imaginary part");
        }
        return NULL;
    }
    re = PyComplex_RealAsDouble(v);
    im = PyComplex_ImagAsDouble(v);
    if (PyErr_Occurred()) {
        return NULL;
    }
    return Py_BuildValue("ddO", re, im, re == z.real && im == z.imag ? Py_True : Py_False);
}

/* What f(x) returns, let go of; then whether x is never freed. */
static PyObject *
values_everlasting(PyObject *m, PyObject *const *args, Py_ssize_t nargs)
{
    PyObject *r;
    int32_t before;

    (void)m;
    if (nargs != 2) {
        PyErr_SetString(PyExc_TypeError, "a function and a value");
        return NULL;
    }
    r = PyObject_CallOneArg(args[0], args[1]);
    if (r == NULL) {
        return NULL;
    }
    if (PyDict_Check(r)) {
        PyObject *k, *v;
        Py_ssize_t pos = 0;
        while (PyDict_Next(r, &pos, &k, &v)) {
            Py_INCREF(v);
            Py_DECREF(v);
        }
    }
    before = (int32_t)Py_REFCNT(args[1]);
    Py_DECREF(r);
    return PyBool_FromLong(before < 0 && (int32_t)Py_REFCNT(args[1]) < 0);
}

/* mapped(a, b, c, d): dictionaries that Py_BuildValue makes, of the given
 * keys and values and of others, or an error's. */
static PyObject *values_mapped(PyObject *self, PyObject *args)
{
    PyObject *a, *b, *c, *d;
    if (!PyArg_ParseTuple(args, "OOOO", &a, &b, &c, &d)) return NULL;
    return Py_BuildValue("({O:O,O:O}{O:i,s:O}{}{i:O,s:s,s:(ii),s:[O],s:{O:O},s:d})",
                         a, b, c, d, a, 7, "x", b, 5, c, "s", "text", "t", 1, 2,
                         "l", b, "m", a, d, "f", 0.5);
}

/* unpaired(a): a key without its value. */
static PyObject *values_unpaired(PyObject *self, PyObject *a)
{
    return Py_BuildValue("{O}", a);
}

static PyMethodDef values_methods[] = {
    {"mapped", values_mapped, METH_VARARGS, NULL},
    {"unpaired", values_unpaired, METH_O, NULL},
    {"resized", values_resized, METH_VARARGS, NULL},
    {"send", values_send, METH_VARARGS, NULL},
    {"slot", values_slot, METH_VARARGS, NULL},
    {"pop_last", values_pop_last, METH_O, NULL},
    {"dict_view", values_dict_view, METH_VARARGS, NULL},
    {"make_class", values_make_class, METH_VARARGS, NULL},
    {"vectored", values_vectored, METH_O, NULL},
    {"spare", values_spare, METH_VARARGS, NULL},
    {"gone", values_gone, METH_NOARGS, NULL},
    {"op", FAST(values_op), METH_FASTCALL, NULL},
    {"seq", FAST(values_seq), METH_FASTCALL, NULL},
    {"chars", values_chars, METH_VARARGS, NULL},
    {"shared", values_shared, METH_VARARGS, NULL},
    {"held", values_held, METH_NOARGS, NULL},
    {"old", values_old, METH_VARARGS, NULL},
    {"count", values_count, METH_VARARGS, NULL},
    {"risen", values_risen, METH_NOARGS, NULL},
    {"named", FAST(values_named), METH_VARARGS | METH_KEYWORDS, NULL},
    {"quick", FAST(values_quick), METH_FASTCALL | METH_KEYWORDS, NULL},
    {"message", values_message, METH_VARARGS, NULL},
    {"compared", values_compared, METH_NOARGS, NULL},
    {"keep", values_keep, METH_VARARGS, NULL},
    {"same", values_same, METH_VARARGS, NULL},
    {"take", values_take, METH_NOARGS, NULL},
    {"nested", FAST(values_nested), METH_FASTCALL, NULL},
    {"list", values_list, METH_VARARGS, NULL},
    {"shown", values_shown, METH_O, NULL},
    {"itself", values_itself, METH_NOARGS, NULL},
    {"start", values_start, METH_NOARGS, NULL},
    {"grow", values_grow, METH_O, NULL},
    {"peek", values_peek, METH_NOARGS, NULL},
    {"poke", values_poke, METH_VARARGS, NULL},
    {"frozen", values_frozen, METH_O, NULL},
    {"text", values_text, METH_VARARGS, NULL},
    {"odd", values_odd, METH_O, NULL},
    {"many", FAST(values_many), METH_FASTCALL, NULL},
    {"method", FAST(values_method), METH_FASTCALL, NULL},
    {"context", FAST(values_context), METH_FASTCALL, NULL},
    {"call", FAST(values_call), METH_FASTCALL | METH_KEYWORDS, NULL},
    {"twice", FAST(values_twice), METH_FASTCALL, NULL},
    {"probe", FAST(values_probe), METH_FASTCALL, NULL},
    {"haskey", FAST(values_haskey), METH_FASTCALL, NULL},
    {"truth", values_truth, METH_O, NULL},
    {"own", FAST(values_own), METH_FASTCALL, NULL},
    {"parsed", FAST(values_parsed), METH_VARARGS | METH_KEYWORDS, NULL},
    {"plain", FAST(values_plain), METH_VARARGS | METH_KEYWORDS, NULL},
    {"follow", FAST(values_follow), METH_FASTCALL, NULL},
    {"hold", values_hold, METH_O, NULL},
    {"blocks", values_blocks, METH_NOARGS, NULL},
    {"api", FAST(values_api), METH_FASTCALL, NULL},
    {"everlasting", FAST(values_everlasting), METH_FASTCALL, NULL},
    {"parts", values_parts, METH_O, NULL},
    {"host", FAST(values_host), METH_FASTCALL, NULL},
    {"special", FAST(values_special), METH_FASTCALL, NULL},
    {"with_dict", FAST(values_with_dict), METH_FASTCALL, NULL},
    {"convert", values_convert, METH_VARARGS, NULL},
    {"cleaned", values_cleaned, METH_VARARGS, NULL},
    {"grouped", values_grouped, METH_VARARGS, NULL},
    {"by_name", FAST(values_by_name), METH_VARARGS | METH_KEYWORDS, NULL},
    {"parse", values_parse, METH_VARARGS, NULL},
    {"built", values_built, METH_NOARGS, NULL},
    {"number", values_number, METH_VARARGS, NULL},
    {"places", values_places, METH_VARARGS, NULL},
    {"real", values_real, METH_O, NULL},
    {"loose", values_loose, METH_O, NULL},
    {NULL},
};

static PyMethodDef *
values_table(void)
{
    return values_methods;
}

static struct PyModuleDef values_module = {
    PyModuleDef_HEAD_INIT,
    .m_name = "_values",
    .m_size = -1,
    .m_methods = values_methods,
};

/* Objects whose type reads and stores attributes by functions that take the
 * name as text, as the functions that f2py makes do: a static type, one that
 * takes its base's, and one from a spec. */

typedef struct {
    PyObject_HEAD
    PyObject *dict;
} FortObject;

static PyObject *
fort_new(PyTypeObject *type, PyObject *Py_UNUSED(args), PyObject *Py_UNUSED(kwds))
{
    FortObject *self = (FortObject *)type->tp_alloc(type, 0);
    if (self != NULL && (self->dict = PyDict_New()) == NULL) {
        Py_CLEAR(self);
    }
    return (PyObject *)self;
}

static void
fort_dealloc(PyObject *self)
{
    PyTypeObject *type = Py_TYPE(self);
    Py_XDECREF(((FortObject *)self)->dict);
    type->tp_free(self);
    if (PyType_HasFeature(type, Py_TPFLAGS_HEAPTYPE)) {
        Py_DECREF(type);
    }
}

static PyObject *
fort_getattr(PyObject *self, char *name)
{
    PyObject *v = PyDict_GetItemString(((FortObject *)self)->dict, name);
    if (v != NULL) {
        return Py_NewRef(v);
    }
    if (strcmp(name, "__doc__") == 0) {
        return PyUnicode_FromString("made by C");
    }
    PyObject *key = PyUnicode_FromString(name);
    if (key == NULL) {
        return NULL;
    }
    v = PyObject_GenericGetAttr(self, key);
    Py_DECREF(key);
    return v;
}

static int
fort_setattr(PyObject *self, char *name, PyObject *v)
{
    PyObject *dict = ((FortObject *)self)->dict;
    if (strcmp(name, "fixed") == 0) {
        PyErr_SetString(PyExc_AttributeError, "over-writing a routine");
        return -1;
    }
    if (v != NULL) {
        return PyDict_SetItemString(dict, name, v);
    }
    if (PyDict_DelItemString(dict, name) < 0) {
        PyErr_SetString(PyExc_AttributeError, "nothing to delete");
        return -1;
    }
    return 0;
}

static PyTypeObject Fort_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "_values.Fort",
    .tp_basicsize = sizeof(FortObject),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .tp_new = fort_new,
    .tp_dealloc = fort_dealloc,
    .tp_getattr = fort_getattr,
    .tp_setattr = fort_setattr,
};

static PyTypeObject FortSub_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "_values.FortSub",
    .tp_flags = Py_TPFLAGS_DEFAULT,
    .tp_base = &Fort_Type,
};

static PyType_Slot fort_slots[] = {
    {Py_tp_new, fort_new},
    {Py_tp_dealloc, fort_dealloc},
    {Py_tp_getattr, fort_getattr},
    {Py_tp_setattr, fort_setattr},
    {0, NULL},
};

static PyType_Spec fort_spec = {
    .name = "_values.FortSpec",
    .basicsize = sizeof(FortObject),
    .flags = Py_TPFLAGS_DEFAULT,
    .slots = fort_slots,
};

static int
add_forts(PyObject *m)
{
    return PyType_Ready(&Fort_Type) < 0 || PyType_Ready(&FortSub_Type) < 0 ||
                   PyModule_AddObjectRef(m, "Fort", (PyObject *)&Fort_Type) < 0 ||
                   PyModule_AddObjectRef(m, "FortSub", (PyObject *)&FortSub_Type) < 0 ||
                   PyModule_Add(m, "FortSpec", PyType_FromSpec(&fort_spec)) < 0
               ? -1
               : 0;
}

/* ---- Copies: types that take their slots from built-in types' structs ---- */

static PyTypeObject Real_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "_values.Real",
    .tp_basicsize = sizeof(PyFloatObject),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
};

static PyTypeObject RowCopy_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "_values.RowCopy",
    .tp_basicsize = sizeof(PyListObject),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
};

/* A type over complex with a repr of its own. */
static PyObject *
turn_repr(PyObject *self)
{
    return PyUnicode_FromFormat("Turn(%ld)", (long)((PyComplexObject *)self)->cval.real);
}

static PyTypeObject Turn_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "_values.Turn",
    .tp_basicsize = sizeof(PyComplexObject),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .tp_repr = turn_repr,
    .tp_str = turn_repr,
};

/* A Real, or a Turn of a complex number, as NumPy makes its scalars: the value
 * is written to the struct. */
static PyObject *
values_real(PyObject *Py_UNUSED(m), PyObject *v)
{
    if (PyComplex_Check(v)) {
        Py_complex z = PyComplex_AsCComplex(v);
        PyObject *turn = Turn_Type.tp_alloc(&Turn_Type, 0);
        if (turn != NULL) {
            ((PyComplexObject *)turn)->cval = z;
        }
        return turn;
    }
    double x = PyFloat_AsDouble(v);
    if (x == -1.0 && PyErr_Occurred()) {
        return NULL;
    }
    PyObject *self = Real_Type.tp_alloc(&Real_Type, 0);
    if (self != NULL) {
        ((PyFloatObject *)self)->ob_fval = x;
    }
    return self;
}

/* ---- Lend: a buffer, unless a format is asked for ---- */

static int
lend_getbuffer(PyObject *self, Py_buffer *view, int flags)
{
    if (flags & PyBUF_FORMAT) {
        view->obj = NULL;
        PyErr_Format(PyExc_TypeError, "%R lends no format", self);
        return -1;
    }
    return PyBuffer_FillInfo(view, self, "lent", 4, 1, flags);
}

static PyBufferProcs lend_as_buffer = {.bf_getbuffer = lend_getbuffer};

static PyTypeObject Lend_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "_values.Lend",
    .tp_basicsize = sizeof(PyObject),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .tp_as_buffer = &lend_as_buffer,
    .tp_new = PyType_GenericNew,
};

/* The same over memory that the type gets for itself, which NumPy does. */
static PyObject *
loose_alloc(PyTypeObject *type, Py_ssize_t Py_UNUSED(n))
{
    PyObject *self = PyObject_Malloc(type->tp_basicsize);
    if (self == NULL) {
        return PyErr_NoMemory();
    }
    memset(self, 0, type->tp_basicsize);
    return PyObject_Init(self, type);
}

static PyTypeObject Loose_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "_values.Loose",
    .tp_basicsize = sizeof(PyFloatObject),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .tp_alloc = loose_alloc,
    .tp_free = PyObject_Free,
};

/* A destructor that ends with its base's. */
static void
loose_turn_dealloc(PyObject *self)
{
    PyComplex_Type.tp_dealloc(self);
}

static PyTypeObject LooseTurn_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "_values.LooseTurn",
    .tp_dealloc = loose_turn_dealloc,
    .tp_basicsize = sizeof(PyComplexObject),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .tp_repr = turn_repr,
    .tp_str = turn_repr,
    .tp_alloc = loose_alloc,
    .tp_free = PyObject_Free,
};

static PyObject *
values_loose(PyObject *Py_UNUSED(m), PyObject *v)
{
    if (PyComplex_Check(v)) {
        Py_complex z = PyComplex_AsCComplex(v);
        PyObject *turn = LooseTurn_Type.tp_alloc(&LooseTurn_Type, 0);
        if (turn != NULL) {
            ((PyComplexObject *)turn)->cval = z;
        }
        return turn;
    }
    double x = PyFloat_AsDouble(v);
    if (x == -1.0 && PyErr_Occurred()) {
        return NULL;
    }
    PyObject *self = Loose_Type.tp_alloc(&Loose_Type, 0);
    if (self != NULL) {
        ((PyFloatObject *)self)->ob_fval = x;
    }
    return self;
}

static int
add_copies(PyObject *m)
{
    Loose_Type.tp_base = &PyFloat_Type;
    LooseTurn_Type.tp_base = &PyComplex_Type;
    if (PyType_Ready(&Loose_Type) < 0 || PyType_Ready(&LooseTurn_Type) < 0 || PyType_Ready(&Lend_Type) < 0 ||
        PyModule_AddObjectRef(m, "Lend", (PyObject *)&Lend_Type) < 0) {
        return -1;
    }
    Real_Type.tp_base = &PyFloat_Type;
    Real_Type.tp_hash = PyFloat_Type.tp_hash;
    Real_Type.tp_repr = PyFloat_Type.tp_repr;
    Real_Type.tp_str = PyFloat_Type.tp_str;
    Real_Type.tp_richcompare = PyFloat_Type.tp_richcompare;
    Real_Type.tp_as_number = PyFloat_Type.tp_as_number;
    RowCopy_Type.tp_base = &PyList_Type;
    RowCopy_Type.tp_iter = PyList_Type.tp_iter;
    RowCopy_Type.tp_repr = PyList_Type.tp_repr;
    RowCopy_Type.tp_as_sequence = PyList_Type.tp_as_sequence;
    RowCopy_Type.tp_as_mapping = PyList_Type.tp_as_mapping;
    Turn_Type.tp_base = &PyComplex_Type;
    return PyType_Ready(&Real_Type) < 0 || PyType_Ready(&Turn_Type) < 0 || PyType_Ready(&RowCopy_Type) < 0 ||
                   PyModule_AddObjectRef(m, "Real", (PyObject *)&Real_Type) < 0 ||
                   PyModule_AddObjectRef(m, "RowCopy", (PyObject *)&RowCopy_Type) < 0
               ? -1
               : 0;
}

/* ---- Vat: what the constructor of a type made from a spec is given ---- */

typedef struct {
    PyObject_HEAD
    PyObject *args;
    PyObject *kwargs;
    PyObject *seen;
    int inits;
} VatObject;

/* Whether the first argument is `what`. */
static int
vat_asked(PyObject *args, const char *what)
{
    return PyTuple_GET_SIZE(args) > 0 && PyUnicode_Check(PyTuple_GET_ITEM(args, 0)) &&
           PyUnicode_CompareWithASCIIString(PyTuple_GET_ITEM(args, 0), what) == 0;
}

static PyObject *
vat_new(PyTypeObject *type, PyObject *args, PyObject *kwargs)
{
    if (vat_asked(args, "fail in new")) {
        PyErr_SetString(PyExc_KeyError, "new");
        return NULL;
    }
    if (vat_asked(args, "given")) {
        return Py_NewRef(PyTuple_GET_ITEM(args, 1));
    }
    VatObject *v = (VatObject *)type->tp_alloc(type, 0);
    if (v != NULL) {
        v->args = Py_NewRef(args);
        v->kwargs = Py_XNewRef(kwargs);
    }
    return (PyObject *)v;
}

static int
vat_init(PyObject *self, PyObject *args, PyObject *kwargs)
{
    VatObject *v = (VatObject *)self;
    if (vat_asked(args, "fail in init")) {
        PyErr_SetString(PyExc_ValueError, "init");
        return -1;
    }
    v->inits++;
    Py_XSETREF(v->seen, PyBool_FromLong(v->args == args && v->kwargs == kwargs));
    return 0;
}

static void
vat_dealloc(PyObject *self)
{
    VatObject *v = (VatObject *)self;
    PyTypeObject *type = Py_TYPE(self);
    Py_XDECREF(v->args);
    Py_XDECREF(v->kwargs);
    Py_XDECREF(v->seen);
    type->tp_free(self);
    Py_DECREF(type);
}

static PyObject *
vat_given(PyObject *self, void *Py_UNUSED(closure))
{
    VatObject *v = (VatObject *)self;
    return Py_BuildValue("OO", v->args, v->kwargs ? v->kwargs : Py_None);
}

static PyGetSetDef vat_getset[] = {
    {"given", vat_given, NULL, "what it was made with", NULL},
    {NULL},
};

static PyMemberDef vat_members[] = {
    {"inits", Py_T_INT, offsetof(VatObject, inits), Py_READONLY, NULL},
    {"seen", Py_T_OBJECT_EX, offsetof(VatObject, seen), Py_READONLY, NULL},
    {NULL},
};

static PyType_Slot vat_slots[] = {
    {Py_tp_new, vat_new},
    {Py_tp_init, vat_init},
    {Py_tp_dealloc, vat_dealloc},
    {Py_tp_getset, vat_getset},
    {Py_tp_members, vat_members},
    {0, NULL},
};

static PyType_Spec vat_spec = {
    .name = "_values.Vat",
    .basicsize = sizeof(VatObject),
    .flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .slots = vat_slots,
};

static PyType_Spec cask_spec = {
    .name = "_values.Cask",
    .basicsize = sizeof(VatObject),
    .flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_IMMUTABLETYPE,
    .slots = vat_slots,
};

static int
add_vats(PyObject *m)
{
    return PyModule_Add(m, "Vat", PyType_FromSpec(&vat_spec)) < 0 ||
                   PyModule_Add(m, "Cask", PyType_FromSpec(&cask_spec)) < 0
               ? -1
               : 0;
}

/* ---- Branch: objects of C that refer to one another, for the collector ---- */

typedef struct {
    PyObject_HEAD
    PyObject *parent;
    PyObject *kids; /* A list. */
    PyObject *other;
} branch;

static long n_branches;
static PyObject *kept_branch;

static PyObject *
branch_new(PyTypeObject *type, PyObject *Py_UNUSED(args), PyObject *Py_UNUSED(kwds))
{
    branch *b = (branch *)type->tp_alloc(type, 0);
    if (b == NULL) {
        return NULL;
    }
    n_branches++;
    b->kids = PyList_New(0);
    if (b->kids == NULL) {
        Py_CLEAR(b);
    }
    return (PyObject *)b;
}

static int
branch_traverse(PyObject *o, visitproc visit, void *arg)
{
    Py_VISIT(Py_TYPE(o));
    Py_VISIT(((branch *)o)->parent);
    Py_VISIT(((branch *)o)->kids);
    Py_VISIT(((branch *)o)->other);
    return 0;
}

static int
branch_clear(PyObject *o)
{
    Py_CLEAR(((branch *)o)->parent);
    Py_CLEAR(((branch *)o)->kids);
    Py_CLEAR(((branch *)o)->other);
    return 0;
}

static void
branch_dealloc(PyObject *o)
{
    PyTypeObject *type = Py_TYPE(o);
    PyObject_GC_UnTrack(o);
    branch_clear(o);
    n_branches--;
    type->tp_free(o);
    Py_DECREF(type);
}

/* b.add(kid): `kid` goes to the end of the list, and has b for its parent. */
static PyObject *
branch_add(PyObject *o, PyObject *kid)
{
    if (PyList_Append(((branch *)o)->kids, kid) < 0) {
        return NULL;
    }
    Py_XSETREF(((branch *)kid)->parent, Py_NewRef(o));
    return Py_NewRef(kid);
}

/* b.grow(n): `n` kids that only C has seen. */
static PyObject *
branch_grow(PyObject *o, PyObject *arg)
{
    for (long n = PyLong_AsLong(arg); n > 0; n--) {
        PyObject *kid = branch_new(Py_TYPE(o), NULL, NULL);
        PyObject *same = kid ? branch_add(o, kid) : NULL;
        Py_XDECREF(kid);
        if (same == NULL) {
            return NULL;
        }
        Py_DECREF(same);
    }
    Py_RETURN_NONE;
}

/* b.pack(x): `other` is a tuple of C's with b and x in it. */
static PyObject *
branch_pack(PyObject *o, PyObject *x)
{
    PyObject *both = PyTuple_Pack(2, o, x);
    if (both == NULL) {
        return NULL;
    }
    Py_XSETREF(((branch *)o)->other, both);
    Py_RETURN_NONE;
}

/* b.table(x): `other` is a dictionary of C's with x and b in it, from which C
   has read. */
static PyObject *
branch_table(PyObject *o, PyObject *x)
{
    PyObject *table = PyDict_New(), *key, *value;
    if (table == NULL || PyDict_SetItem(table, x, o) < 0 ||
        PyDict_SetItemString(table, "x", x) < 0 || PyDict_GetItem(table, x) != o ||
        PyDict_GetItemString(table, "x") != x) {
        Py_XDECREF(table);
        return PyErr_Occurred() ? NULL : PyErr_Format(PyExc_ValueError, "not found");
    }
    for (Py_ssize_t at = 0; PyDict_Next(table, &at, &key, &value);) {
    }
    Py_XSETREF(((branch *)o)->other, table);
    Py_RETURN_NONE;
}

/* b.keep(): C has a reference of its own to b, instead of the last such. */
static PyObject *
branch_keep(PyObject *o, PyObject *Py_UNUSED(none))
{
    Py_XSETREF(kept_branch, Py_NewRef(o));
    Py_RETURN_NONE;
}

static PyMethodDef branch_methods[] = {
    {"add", branch_add, METH_O, NULL},
    {"grow", branch_grow, METH_O, NULL},
    {"pack", branch_pack, METH_O, NULL},
    {"table", branch_table, METH_O, NULL},
    {"keep", branch_keep, METH_NOARGS, NULL},
    {NULL, NULL, 0, NULL},
};

static PyMemberDef branch_members[] = {
    {"parent", Py_T_OBJECT_EX, offsetof(branch, parent), Py_READONLY, NULL},
    {"kids", Py_T_OBJECT_EX, offsetof(branch, kids), Py_READONLY, NULL},
    {"other", Py_T_OBJECT_EX, offsetof(branch, other), 0, NULL},
    {NULL, 0, 0, 0, NULL},
};

static PyType_Slot branch_slots[] = {
    {Py_tp_new, branch_new},         {Py_tp_dealloc, branch_dealloc},
    {Py_tp_traverse, branch_traverse}, {Py_tp_clear, branch_clear},
    {Py_tp_methods, branch_methods}, {Py_tp_members, branch_members},
    {0, NULL},
};

static PyType_Spec branch_spec = {
    "_values.Branch", sizeof(branch), 0,
    Py_TPFLAGS_DEFAULT | Py_TPFLAGS_HAVE_GC | Py_TPFLAGS_BASETYPE, branch_slots,
};

/* branches(): how many there are; what `keep` kept, if anything. */
static PyObject *
values_branches(PyObject *Py_UNUSED(m), PyObject *Py_UNUSED(none))
{
    return Py_BuildValue("(lO)", n_branches, kept_branch ? kept_branch : Py_None);
}

static PyMethodDef branches_def = {"branches", values_branches, METH_NOARGS, NULL};

/* Table and Rack: a dictionary and a list with an object more, whose types go
 * on to the base's functions as CPython's own subclasses in C do. */
typedef struct {
    PyDictObject dict;
    PyObject *more;
} table;

typedef struct {
    PyListObject list;
    PyObject *more;
} rack;

static int n_over = 0;

#define OVER(name, type, base)                                                \
    static int name##_traverse(PyObject *o, visitproc visit, void *arg)       \
    {                                                                         \
        Py_VISIT(((type *)o)->more);                                          \
        return base.tp_traverse(o, visit, arg);                               \
    }                                                                         \
    static int name##_clear(PyObject *o)                                      \
    {                                                                         \
        Py_CLEAR(((type *)o)->more);                                          \
        return base.tp_clear(o);                                              \
    }                                                                         \
    static void name##_dealloc(PyObject *o)                                   \
    {                                                                         \
        PyObject_GC_UnTrack(o);                                               \
        Py_CLEAR(((type *)o)->more);                                          \
        n_over--;                                                             \
        base.tp_dealloc(o);                                                   \
    }                                                                         \
    static int name##_init(PyObject *o, PyObject *args, PyObject *kwargs)     \
    {                                                                         \
        n_over++;                                                             \
        return base.tp_init(o, args, kwargs);                                 \
    }                                                                         \
    static PyMemberDef name##_members[] = {                                   \
        {"more", Py_T_OBJECT_EX, offsetof(type, more), 0, NULL},              \
        {NULL, 0, 0, 0, NULL},                                                \
    };

OVER(table, table, PyDict_Type)
OVER(rack, rack, PyList_Type)

#define OVER_TYPE(kind, spelled, name)                                        \
    static PyTypeObject kind = {                                              \
        PyVarObject_HEAD_INIT(NULL, 0).tp_name = "_values." spelled,          \
        .tp_basicsize = sizeof(name),                                         \
        .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE | Py_TPFLAGS_HAVE_GC, \
        .tp_traverse = name##_traverse,                                       \
        .tp_clear = name##_clear,                                             \
        .tp_dealloc = name##_dealloc,                                         \
        .tp_init = name##_init,                                               \
        .tp_members = name##_members,                                         \
    };

OVER_TYPE(Table_Type, "Table", table)
OVER_TYPE(Rack_Type, "Rack", rack)

/* over(): how many tables and racks there are. */
static PyObject *
values_over(PyObject *Py_UNUSED(m), PyObject *Py_UNUSED(none))
{
    return PyLong_FromLong(n_over);
}

static PyMethodDef over_def = {"over", values_over, METH_NOARGS, NULL};

static int
add_over(PyObject *m)
{
    Table_Type.tp_base = &PyDict_Type;
    Rack_Type.tp_base = &PyList_Type;
    if (PyType_Ready(&Table_Type) < 0 || PyType_Ready(&Rack_Type) < 0) return -1;
    if (PyModule_AddObjectRef(m, "Table", (PyObject *)&Table_Type) < 0) return -1;
    if (PyModule_AddObjectRef(m, "Rack", (PyObject *)&Rack_Type) < 0) return -1;
    return PyModule_Add(m, "over", PyCFunction_New(&over_def, NULL));
}

PyMODINIT_FUNC
PyInit__values(void)
{
    if (PyType_Ready(&Dial_Type) < 0 || PyType_Ready(&Num_Type) < 0 || PyType_Ready(&Row_Type) < 0 || PyType_Ready(&Echo_Type) < 0 ||
        PyType_Ready(&Open_Type) < 0 || PyType_Ready(&Wide_Type) < 0 ||
        PyType_Ready(&Link_Type) < 0 || PyType_Ready(&Kind_Type) < 0 ||
        PyType_Ready(&Opts_Type) < 0 ||
        (Meta_Type.tp_base = &PyType_Type, PyType_Ready(&Meta_Type) < 0) ||
        PyType_Ready(&Made_Type) < 0 || PyType_Ready(&MadeSub_Type) < 0 ||
        PyType_Ready(&Hook_Type) < 0 || PyType_Ready(&Pair_Type) < 0 ||
        PyType_Ready(&PairOwn_Type) < 0 || PyType_Ready(&Caller_Type) < 0 ||
        PyType_Ready(&Base_Type) < 0 || PyType_Ready(&Host_Type) < 0) {
        return NULL;
    }
    num_kind_object = PyObject_CallOneArg((PyObject *)&Kind_Type, (PyObject *)&Num_Type);
    if (num_kind_object == NULL) {
        return NULL;
    }
    PyObject *m = PyModule_Create(&values_module);
    if (m != NULL && (PyModule_AddObjectRef(m, "Dial", (PyObject *)&Dial_Type) < 0 ||
                      PyModule_AddObjectRef(m, "Num", (PyObject *)&Num_Type) < 0 ||
                      PyModule_AddObjectRef(m, "Row", (PyObject *)&Row_Type) < 0 ||
                      PyModule_AddObjectRef(m, "Echo", (PyObject *)&Echo_Type) < 0 ||
                      PyModule_AddObjectRef(m, "Open", (PyObject *)&Open_Type) < 0 ||
                      PyModule_AddObjectRef(m, "Wide", (PyObject *)&Wide_Type) < 0 ||
                      PyModule_AddObjectRef(m, "Link", (PyObject *)&Link_Type) < 0 ||
                      PyModule_AddObjectRef(m, "Kind", (PyObject *)&Kind_Type) < 0 ||
                      PyModule_AddObjectRef(m, "Opts", (PyObject *)&Opts_Type) < 0 ||
                      PyModule_AddObjectRef(m, "Made", (PyObject *)&Made_Type) < 0 ||
                      PyModule_AddObjectRef(m, "MadeSub", (PyObject *)&MadeSub_Type) < 0 ||
                      PyModule_AddObjectRef(m, "Hook", (PyObject *)&Hook_Type) < 0 ||
                      PyModule_AddObjectRef(m, "Pair", (PyObject *)&Pair_Type) < 0 ||
                      PyModule_AddObjectRef(m, "PairOwn", (PyObject *)&PairOwn_Type) < 0 ||
                      PyModule_AddObjectRef(m, "Caller", (PyObject *)&Caller_Type) < 0 ||
                      PyModule_AddObjectRef(m, "Base", (PyObject *)&Base_Type) < 0 ||
                      PyModule_AddObjectRef(m, "Host", (PyObject *)&Host_Type) < 0 ||
                      add_tagged(m) < 0 || add_owners(m) < 0 || add_forts(m) < 0 || add_copies(m) < 0 || add_vats(m) < 0 ||
                      add_spares(m) < 0 || add_over(m) < 0 ||
                      PyModule_Add(m, "Func", PyType_FromSpec(&func_spec)) < 0 ||
                      PyModule_Add(m, "Branch", PyType_FromSpec(&branch_spec)) < 0 ||
                      PyModule_Add(m, "branches", PyCFunction_New(&branches_def, NULL)) < 0 ||
                      PyModule_Add(m, "Bare", PyType_FromSpec(&bare_spec)) < 0)) {
        Py_CLEAR(m);
    }
    return m;
}
