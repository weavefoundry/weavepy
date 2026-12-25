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
#include <stddef.h>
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

static PyMethodDef base_methods[] = {
    {"double", base_double, METH_NOARGS, NULL},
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

static PyMethodDef values_methods[] = {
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
    {"follow", FAST(values_follow), METH_FASTCALL, NULL},
    {"hold", values_hold, METH_O, NULL},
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
    if (PyType_Ready(&Num_Type) < 0 || PyType_Ready(&Row_Type) < 0 || PyType_Ready(&Echo_Type) < 0 ||
        PyType_Ready(&Link_Type) < 0 || PyType_Ready(&Kind_Type) < 0 ||
        PyType_Ready(&Hook_Type) < 0 || PyType_Ready(&Caller_Type) < 0 ||
        PyType_Ready(&Base_Type) < 0) {
        return NULL;
    }
    num_kind_object = PyObject_CallOneArg((PyObject *)&Kind_Type, (PyObject *)&Num_Type);
    if (num_kind_object == NULL) {
        return NULL;
    }
    PyObject *m = PyModule_Create(&values_module);
    if (m != NULL && (PyModule_AddObjectRef(m, "Num", (PyObject *)&Num_Type) < 0 ||
                      PyModule_AddObjectRef(m, "Row", (PyObject *)&Row_Type) < 0 ||
                      PyModule_AddObjectRef(m, "Echo", (PyObject *)&Echo_Type) < 0 ||
                      PyModule_AddObjectRef(m, "Link", (PyObject *)&Link_Type) < 0 ||
                      PyModule_AddObjectRef(m, "Kind", (PyObject *)&Kind_Type) < 0 ||
                      PyModule_AddObjectRef(m, "Hook", (PyObject *)&Hook_Type) < 0 ||
                      PyModule_AddObjectRef(m, "Caller", (PyObject *)&Caller_Type) < 0 ||
                      PyModule_AddObjectRef(m, "Base", (PyObject *)&Base_Type) < 0 ||
                      PyModule_Add(m, "Bare", PyType_FromSpec(&bare_spec)) < 0)) {
        Py_CLEAR(m);
    }
    return m;
}
