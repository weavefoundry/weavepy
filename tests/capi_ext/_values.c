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
#include <stdlib.h>
#include <string.h>

#define FAST(f) ((PyCFunction)(void (*)(void))(f))

/* ---- Num ---- */

typedef struct {
    PyObject_HEAD
    double v;
} Num;

static PyTypeObject Num_Type;
static PyTypeObject Row_Type;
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

static PyNumberMethods num_number = {
    .nb_add = num_add,
    .nb_subtract = num_sub,
    .nb_multiply = num_mul,
    .nb_true_divide = num_div,
    .nb_float = num_float,
    .nb_int = num_int,
    .nb_bool = num_bool,
};

static PyMethodDef num_methods[] = {
    {"item", num_item, METH_NOARGS, NULL},
    {"plus", FAST(num_plus), METH_FASTCALL, NULL},
    {NULL},
};

static PyGetSetDef num_getset[] = {
    {"half", num_half, NULL, NULL, NULL},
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

static PyGetSetDef row_getset[] = {
    {"shape", row_shape, NULL, NULL, NULL},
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

static PyMethodDef values_methods[] = {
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
    {NULL},
};

static struct PyModuleDef values_module = {
    PyModuleDef_HEAD_INIT,
    .m_name = "_values",
    .m_size = -1,
    .m_methods = values_methods,
};

PyMODINIT_FUNC
PyInit__values(void)
{
    if (PyType_Ready(&Num_Type) < 0 || PyType_Ready(&Row_Type) < 0 ||
        PyType_Ready(&Link_Type) < 0) {
        return NULL;
    }
    PyObject *m = PyModule_Create(&values_module);
    if (m != NULL && (PyModule_AddObjectRef(m, "Num", (PyObject *)&Num_Type) < 0 ||
                      PyModule_AddObjectRef(m, "Row", (PyObject *)&Row_Type) < 0 ||
                      PyModule_AddObjectRef(m, "Link", (PyObject *)&Link_Type) < 0)) {
        Py_CLEAR(m);
    }
    return m;
}
