/*
 * _calls: calls that cross between Python and C in every calling
 * convention, and a type whose operators, attributes and iteration are C
 * functions.
 *
 * The runtime keeps the C form of a list or a dictionary between calls,
 * lends an instance to a call without pinning it, and runs a type's slots
 * from compiled code. The driver in crates/weavepy-capi/tests/capi_calls.rs
 * checks that none of it shows.
 *
 * Compiled against the stock CPython 3.14 headers.
 */
#define PY_SSIZE_T_CLEAN
#include <Python.h>
#include <stddef.h>

#define FAST(f) ((PyCFunction)(void (*)(void))(f))

typedef struct {
    PyObject_HEAD
    double x;
    double y;
    PyObject *tag;
} Vec;

static PyTypeObject Vec_Type;
static PyObject *kept = NULL;

static PyObject *
vec_make(double x, double y)
{
    Vec *v = PyObject_GC_New(Vec, &Vec_Type);
    if (v == NULL) {
        return NULL;
    }
    v->x = x;
    v->y = y;
    v->tag = NULL;
    PyObject_GC_Track(v);
    return (PyObject *)v;
}

static PyObject *
vec_new(PyTypeObject *type, PyObject *args, PyObject *kwargs)
{
    return type->tp_alloc(type, 0);
}

static int
vec_init(Vec *self, PyObject *args, PyObject *kwargs)
{
    static char *names[] = {"x", "y", NULL};
    return PyArg_ParseTupleAndKeywords(args, kwargs, "|dd", names, &self->x,
                                       &self->y)
               ? 0
               : -1;
}

static int
vec_traverse(Vec *self, visitproc visit, void *arg)
{
    Py_VISIT(self->tag);
    return 0;
}

static int
vec_clear(Vec *self)
{
    Py_CLEAR(self->tag);
    return 0;
}

static void
vec_dealloc(Vec *self)
{
    PyObject_GC_UnTrack(self);
    Py_CLEAR(self->tag);
    Py_TYPE(self)->tp_free(self);
}

static PyObject *
vec_add(PyObject *a, PyObject *b)
{
    if (!PyObject_TypeCheck(a, &Vec_Type) || !PyObject_TypeCheck(b, &Vec_Type)) {
        Py_RETURN_NOTIMPLEMENTED;
    }
    return vec_make(((Vec *)a)->x + ((Vec *)b)->x, ((Vec *)a)->y + ((Vec *)b)->y);
}

static PyObject *
vec_negative(PyObject *a)
{
    return vec_make(-((Vec *)a)->x, -((Vec *)a)->y);
}

static int
vec_bool(PyObject *a)
{
    return ((Vec *)a)->x != 0.0 || ((Vec *)a)->y != 0.0;
}

static PyObject *
vec_float(PyObject *a)
{
    return PyFloat_FromDouble(((Vec *)a)->x);
}

static Py_ssize_t
vec_length(PyObject *a)
{
    return 2;
}

static PyObject *
vec_subscript(PyObject *a, PyObject *key)
{
    Py_ssize_t i = PyNumber_AsSsize_t(key, PyExc_IndexError);
    if (i == -1 && PyErr_Occurred()) {
        return NULL;
    }
    if (i < 0 || i > 1) {
        PyErr_SetString(PyExc_IndexError, "Vec index out of range");
        return NULL;
    }
    return PyFloat_FromDouble(i ? ((Vec *)a)->y : ((Vec *)a)->x);
}

static int
vec_ass_subscript(PyObject *a, PyObject *key, PyObject *value)
{
    if (value == NULL) {
        PyErr_SetString(PyExc_TypeError, "can't delete a coordinate");
        return -1;
    }
    double d = PyFloat_AsDouble(value);
    if (d == -1.0 && PyErr_Occurred()) {
        return -1;
    }
    ((Vec *)a)->x = d;
    return 0;
}

static PyObject *
vec_richcompare(PyObject *a, PyObject *b, int op)
{
    if (!PyObject_TypeCheck(a, &Vec_Type) || !PyObject_TypeCheck(b, &Vec_Type)) {
        Py_RETURN_NOTIMPLEMENTED;
    }
    Py_RETURN_RICHCOMPARE(((Vec *)a)->x, ((Vec *)b)->x, op);
}

static Py_hash_t
vec_hash(PyObject *a)
{
    return (Py_hash_t)((Vec *)a)->x + 1;
}

static PyObject *
vec_call(PyObject *self, PyObject *args, PyObject *kwargs)
{
    return Py_NewRef(args);
}

static PyObject *
vec_get_sum(Vec *self, void *closure)
{
    return PyFloat_FromDouble(self->x + self->y);
}

static PyObject *
vec_dot(Vec *self, PyObject *other)
{
    if (!PyObject_TypeCheck(other, &Vec_Type)) {
        PyErr_SetString(PyExc_TypeError, "dot() needs a Vec");
        return NULL;
    }
    return PyFloat_FromDouble(self->x * ((Vec *)other)->x +
                              self->y * ((Vec *)other)->y);
}

static PyObject *
vec_norm(Vec *self, PyObject *unused)
{
    return PyFloat_FromDouble(self->x * self->x + self->y * self->y);
}

/* Keeps a reference to the receiver after the call is over. */
static PyObject *
vec_keep(PyObject *self, PyObject *unused)
{
    Py_XSETREF(kept, Py_NewRef(self));
    Py_RETURN_NONE;
}

static PyObject *vec_iter(PyObject *self);

static PyMemberDef vec_members[] = {
    {"x", Py_T_DOUBLE, offsetof(Vec, x), 0, NULL},
    {"y", Py_T_DOUBLE, offsetof(Vec, y), 0, NULL},
    {"tag", _Py_T_OBJECT, offsetof(Vec, tag), 0, NULL},
    {NULL},
};
static PyGetSetDef vec_getset[] = {
    {"sum", (getter)vec_get_sum, NULL, NULL, NULL},
    {NULL},
};
static PyMethodDef vec_methods[] = {
    {"dot", (PyCFunction)vec_dot, METH_O, NULL},
    {"norm", (PyCFunction)vec_norm, METH_NOARGS, NULL},
    {"keep", (PyCFunction)vec_keep, METH_NOARGS, NULL},
    {NULL},
};
static PyNumberMethods vec_number = {
    .nb_add = vec_add,
    .nb_negative = vec_negative,
    .nb_bool = vec_bool,
    .nb_float = vec_float,
};
static PyMappingMethods vec_mapping = {
    .mp_length = vec_length,
    .mp_subscript = vec_subscript,
    .mp_ass_subscript = vec_ass_subscript,
};
static PyTypeObject Vec_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "_calls.Vec",
    .tp_basicsize = sizeof(Vec),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE | Py_TPFLAGS_HAVE_GC,
    .tp_new = vec_new,
    .tp_init = (initproc)vec_init,
    .tp_traverse = (traverseproc)vec_traverse,
    .tp_clear = (inquiry)vec_clear,
    .tp_dealloc = (destructor)vec_dealloc,
    .tp_as_number = &vec_number,
    .tp_as_mapping = &vec_mapping,
    .tp_richcompare = vec_richcompare,
    .tp_hash = vec_hash,
    .tp_members = vec_members,
    .tp_getset = vec_getset,
    .tp_methods = vec_methods,
    .tp_call = vec_call,
    .tp_iter = vec_iter,
};

/* Counts to n, then ends plainly, with a value, or with an error. */
typedef struct {
    PyObject_HEAD
    long i;
    long n;
    int ending;
} Count;

static PyObject *
count_next(Count *self)
{
    if (self->i < self->n) {
        return PyLong_FromLong(1000 + self->i++);
    }
    if (self->ending == 1) {
        PyObject *value = PyLong_FromLong(self->n);
        PyErr_SetObject(PyExc_StopIteration, value);
        Py_XDECREF(value);
    }
    else if (self->ending == 2) {
        PyErr_SetString(PyExc_ValueError, "count failed");
    }
    return NULL;
}

static PyTypeObject Count_Type = {
    PyVarObject_HEAD_INIT(NULL, 0)
    .tp_name = "_calls.Count",
    .tp_basicsize = sizeof(Count),
    .tp_flags = Py_TPFLAGS_DEFAULT,
    .tp_iter = PyObject_SelfIter,
    .tp_iternext = (iternextfunc)count_next,
};

static PyObject *
count_make(long n, int ending)
{
    /* Half of them in memory that this module asks for itself. */
    static int turn = 0;
    Count *c = turn++ % 2 ? PyObject_New(Count, &Count_Type)
                          : (Count *)PyObject_Malloc(sizeof(Count));
    if (c != NULL && turn % 2) {
        PyObject_Init((PyObject *)c, &Count_Type);
    }
    if (c != NULL) {
        c->i = 0;
        c->n = n;
        c->ending = ending;
    }
    return (PyObject *)c;
}

static PyObject *
vec_iter(PyObject *self)
{
    return count_make(2, 0);
}

/* The module's functions. */

static PyObject *
calls_noargs(PyObject *m, PyObject *unused)
{
    Py_RETURN_NONE;
}

static PyObject *
calls_one(PyObject *m, PyObject *o)
{
    return Py_NewRef(o);
}

static PyObject *
calls_fast(PyObject *m, PyObject *const *args, Py_ssize_t n)
{
    return n ? Py_NewRef(args[n - 1]) : PyLong_FromLong(0);
}

static PyObject *
calls_varargs(PyObject *m, PyObject *args)
{
    PyObject *a, *b;
    return PyArg_ParseTuple(args, "OO", &a, &b) ? Py_NewRef(b) : NULL;
}

static PyObject *
calls_keywords(PyObject *m, PyObject *args, PyObject *kwargs)
{
    static char *names[] = {"a", "b", NULL};
    PyObject *a, *b = Py_None;
    if (!PyArg_ParseTupleAndKeywords(args, kwargs, "O|O", names, &a, &b)) {
        return NULL;
    }
    return PyTuple_Pack(2, a, b);
}

static PyObject *
calls_sum(PyObject *m, PyObject *list)
{
    double total = 0.0;
    for (Py_ssize_t i = 0; i < PyList_GET_SIZE(list); i++) {
        total += PyFloat_AsDouble(PyList_GET_ITEM(list, i));
    }
    return PyErr_Occurred() ? NULL : PyFloat_FromDouble(total);
}

static PyObject *
calls_length(PyObject *m, PyObject *o)
{
    PyObject *item, *it = PyObject_GetIter(o);
    long n = 0;
    if (it == NULL) {
        return NULL;
    }
    while ((item = PyIter_Next(it)) != NULL) {
        n++;
        Py_DECREF(item);
    }
    Py_DECREF(it);
    return PyErr_Occurred() ? NULL : PyLong_FromLong(n);
}

static PyObject *
calls_dict_get(PyObject *m, PyObject *const *args, Py_ssize_t n)
{
    PyObject *v = PyDict_GetItemWithError(args[0], args[1]);
    return v == NULL ? (PyErr_Occurred() ? NULL : Py_NewRef(Py_None)) : Py_NewRef(v);
}

static PyObject *
calls_dict_sum(PyObject *m, PyObject *dict)
{
    Py_ssize_t pos = 0;
    PyObject *key, *value;
    long total = 0;
    while (PyDict_Next(dict, &pos, &key, &value)) {
        total += PyLong_AsLong(value);
    }
    return PyErr_Occurred() ? NULL : PyLong_FromLong(total);
}

static PyObject *
calls_dict_del(PyObject *m, PyObject *const *args, Py_ssize_t n)
{
    if (PyDict_DelItem(args[0], args[1]) < 0) {
        return NULL;
    }
    Py_RETURN_NONE;
}

static PyObject *
calls_call(PyObject *m, PyObject *const *args, Py_ssize_t n)
{
    return PyObject_Vectorcall(args[0], args + 1, n - 1, NULL);
}

static PyObject *
calls_take(PyObject *m, PyObject *unused)
{
    PyObject *o = kept;
    kept = NULL;
    return o == NULL ? Py_NewRef(Py_None) : o;
}

static PyObject *
calls_keep(PyObject *m, PyObject *o)
{
    Py_XSETREF(kept, Py_NewRef(o));
    Py_RETURN_NONE;
}

static PyObject *
calls_count(PyObject *m, PyObject *args)
{
    long n;
    int ending = 0;
    return PyArg_ParseTuple(args, "l|i", &n, &ending) ? count_make(n, ending) : NULL;
}

/* A function named like a builtin that it isn't. */
static PyObject *
calls_len(PyObject *m, PyObject *o)
{
    return PyUnicode_FromString("the extension's len");
}

static PyMethodDef calls_methods[] = {
    {"noargs", calls_noargs, METH_NOARGS, NULL},
    {"one", calls_one, METH_O, NULL},
    {"fast", FAST(calls_fast), METH_FASTCALL, NULL},
    {"varargs", calls_varargs, METH_VARARGS, NULL},
    {"keywords", FAST(calls_keywords), METH_VARARGS | METH_KEYWORDS, NULL},
    {"sum_items", calls_sum, METH_O, NULL},
    {"length", calls_length, METH_O, NULL},
    {"dict_get", FAST(calls_dict_get), METH_FASTCALL, NULL},
    {"dict_sum", calls_dict_sum, METH_O, NULL},
    {"dict_del", FAST(calls_dict_del), METH_FASTCALL, NULL},
    {"call", FAST(calls_call), METH_FASTCALL, NULL},
    {"keep", calls_keep, METH_O, NULL},
    {"take", calls_take, METH_NOARGS, NULL},
    {"count", calls_count, METH_VARARGS, NULL},
    {"len", calls_len, METH_O, NULL},
    {NULL},
};

static struct PyModuleDef calls_module = {
    PyModuleDef_HEAD_INIT,
    .m_name = "_calls",
    .m_size = -1,
    .m_methods = calls_methods,
};

PyMODINIT_FUNC
PyInit__calls(void)
{
    if (PyType_Ready(&Vec_Type) < 0 || PyType_Ready(&Count_Type) < 0) {
        return NULL;
    }
    PyObject *m = PyModule_Create(&calls_module);
    if (m != NULL && PyModule_AddObjectRef(m, "Vec", (PyObject *)&Vec_Type) < 0) {
        Py_CLEAR(m);
    }
    return m;
}
