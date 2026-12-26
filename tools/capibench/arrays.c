/* A small stand-in for the shapes of an array library: static types readied by
 * hand, a scalar type over (Floating, float) whose tp_alloc is its own, an
 * array type with sequence, mapping, and number suites, a ufunc-like callable
 * with an instance vectorcall and __call__, and reductions that call a Python
 * function. */
#define PY_SSIZE_T_CLEAN
#include <Python.h>
#include <structmember.h>
#define MAXN 64
typedef struct {
    PyObject_HEAD double v;
} F64;
typedef struct {
    PyObject_HEAD double *data;
    Py_ssize_t n;
    PyObject *base;
    PyObject *descr;
    PyObject *weak;
} Arr;
typedef struct {
    PyObject_HEAD int kind;
    const char *name;
    vectorcallfunc vc;
} Uf;
typedef struct {
    PyObject_HEAD int k;
} Descr;
static PyTypeObject Arr_T, F64_T, Gen_T, Fl_T, Uf_T, Descr_T;
static PyObject *the_descr, *py_sum, *uf_add, *uf_mul, *uf_less, *uf_sqrt,
    *extobj, *n_reduce, *arr_fn;

static PyObject *f64_alloc(PyTypeObject *t, Py_ssize_t n) {
    PyObject *o = PyObject_Malloc(t->tp_basicsize + n * t->tp_itemsize);
    if (!o)
        return PyErr_NoMemory();
    memset(o, 0, t->tp_basicsize);
    PyObject_Init(o, t);
    return o;
}
static void f64_del(PyObject *o) { Py_TYPE(o)->tp_free(o); }
static PyObject *mk(double v) {
    F64 *f = (F64 *)F64_T.tp_alloc(&F64_T, 0);
    if (f)
        f->v = v;
    return (PyObject *)f;
}
static int as_d(PyObject *o, double *d) {
    if (Py_TYPE(o) == &F64_T) {
        *d = ((F64 *)o)->v;
        return 1;
    }
    if (PyFloat_CheckExact(o)) {
        *d = PyFloat_AS_DOUBLE(o);
        return 1;
    }
    if (PyLong_CheckExact(o)) {
        *d = PyLong_AsDouble(o);
        return 1;
    }
    return 0;
}
static PyObject *g_bin(PyObject *a, PyObject *b, int k) {
    double x, y;
    if (Py_TYPE(b) == &Arr_T || Py_TYPE(a) == &Arr_T)
        Py_RETURN_NOTIMPLEMENTED;
    if (!as_d(a, &x) || !as_d(b, &y))
        Py_RETURN_NOTIMPLEMENTED;
    return mk(k == 0 ? x + y : x * y);
}
static PyObject *g_add(PyObject *a, PyObject *b) { return g_bin(a, b, 0); }
static PyObject *g_mul(PyObject *a, PyObject *b) { return g_bin(a, b, 1); }
static PyObject *g_float(PyObject *a) {
    return PyFloat_FromDouble(((F64 *)a)->v);
}
static int g_bool(PyObject *a) { return ((F64 *)a)->v != 0; }
static PyObject *g_cmp(PyObject *a, PyObject *b, int op) {
    double x, y;
    if (!as_d(a, &x) || !as_d(b, &y))
        Py_RETURN_NOTIMPLEMENTED;
    Py_RETURN_RICHCOMPARE(x, y, op);
}
static PyObject *g_repr(PyObject *a) {
    char b[64];
    snprintf(b, 64, "F64(%g)", ((F64 *)a)->v);
    return PyUnicode_FromString(b);
}
static PyObject *g_dtype(PyObject *a, void *c) { return Py_NewRef(the_descr); }
static PyObject *g_item(PyObject *a, PyObject *u) {
    return PyFloat_FromDouble(((F64 *)a)->v);
}
static PyNumberMethods g_nb = {.nb_add = g_add,
                               .nb_multiply = g_mul,
                               .nb_float = g_float,
                               .nb_bool = g_bool};
static PyMethodDef g_m[] = {{"item", g_item, METH_NOARGS}, {0}};
static PyGetSetDef g_gs[] = {{"dtype", g_dtype}, {0}};
static PyTypeObject Gen_T = {
    PyVarObject_HEAD_INIT(NULL, 0).tp_name = "arrays.generic",
    .tp_basicsize = sizeof(PyObject),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .tp_as_number = &g_nb,
    .tp_methods = g_m,
    .tp_getset = g_gs,
    .tp_dealloc = f64_del,
    .tp_alloc = f64_alloc,
    .tp_free = PyObject_Free};
static PyTypeObject Fl_T = {
    PyVarObject_HEAD_INIT(NULL, 0).tp_name = "arrays.floating",
    .tp_basicsize = sizeof(PyObject),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE, .tp_base = &Gen_T};
static PyObject *f64_new(PyTypeObject *t, PyObject *a, PyObject *k) {
    double d = 0;
    if (!PyArg_ParseTuple(a, "|d", &d))
        return NULL;
    return mk(d);
}
static Py_hash_t f64_hash(PyObject *o) {
    return PyFloat_Type.tp_hash == NULL ? 0 : (Py_hash_t)((F64 *)o)->v;
}
static PyTypeObject F64_T = {
    PyVarObject_HEAD_INIT(NULL, 0).tp_name = "arrays.float64",
    .tp_basicsize = sizeof(F64),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .tp_new = f64_new,
    .tp_as_number = &g_nb,
    .tp_richcompare = g_cmp,
    .tp_hash = f64_hash,
    .tp_repr = g_repr,
    .tp_alloc = f64_alloc,
    .tp_dealloc = f64_del,
    .tp_free = PyObject_Free};

static PyTypeObject Descr_T = {
    PyVarObject_HEAD_INIT(NULL, 0).tp_name = "arrays.dtype",
    .tp_basicsize = sizeof(Descr), .tp_flags = Py_TPFLAGS_DEFAULT};

static Arr *arr_make(Py_ssize_t n) {
    Arr *a = (Arr *)Arr_T.tp_alloc(&Arr_T, 0);
    if (!a)
        return NULL;
    a->data = malloc(sizeof(double) * (n ? n : 1));
    a->n = n;
    a->descr = Py_NewRef(the_descr);
    /* numpy asks for its allocator handler in a context variable */
    PyObject *h = NULL;
    if (PyContextVar_Get(extobj, NULL, &h) < 0)
        return NULL;
    Py_XDECREF(h);
    return a;
}
static void arr_del(Arr *a) {
    if (a->weak)
        PyObject_ClearWeakRefs((PyObject *)a);
    if (a->base)
        Py_DECREF(a->base);
    else
        free(a->data);
    Py_XDECREF(a->descr);
    Py_TYPE(a)->tp_free((PyObject *)a);
}
static Arr *arr_from(PyObject *o) {
    if (Py_TYPE(o) == &Arr_T)
        return (Arr *)Py_NewRef(o);
    double d;
    if (as_d(o, &d)) {
        Arr *a = arr_make(1);
        if (a)
            a->data[0] = d;
        return a;
    }
    PyObject *f = PySequence_Fast(o, "sequence");
    if (!f)
        return NULL;
    Py_ssize_t n = PySequence_Fast_GET_SIZE(f);
    Arr *a = arr_make(n);
    for (Py_ssize_t i = 0; a && i < n; i++) {
        if (!as_d(PySequence_Fast_GET_ITEM(f, i), &d)) {
            PyErr_SetString(PyExc_TypeError, "number");
            Py_CLEAR(a);
        } else
            a->data[i] = d;
    }
    Py_DECREF(f);
    return a;
}
static PyObject *uf_call(PyObject *s, PyObject *const *args, size_t nf,
                         PyObject *kw) {
    Py_ssize_t n = PyVectorcall_NARGS(nf);
    Uf *u = (Uf *)s;
    if (n < 1) {
        PyErr_SetString(PyExc_TypeError, "args");
        return NULL;
    }
    PyObject *h = NULL;
    if (PyContextVar_Get(extobj, NULL, &h) < 0)
        return NULL;
    Py_XDECREF(h);
    Arr *a = arr_from(args[0]);
    if (!a)
        return NULL;
    Arr *b = n > 1 ? arr_from(args[1]) : NULL;
    if (n > 1 && !b) {
        Py_DECREF(a);
        return NULL;
    }
    Py_ssize_t m = a->n;
    if (b && b->n > m)
        m = b->n;
    Arr *r = arr_make(m);
    for (Py_ssize_t i = 0; i < m; i++) {
        double x = a->data[a->n == 1 ? 0 : i],
               y = b ? b->data[b->n == 1 ? 0 : i] : 0;
        r->data[i] = u->kind == 0   ? x + y
                     : u->kind == 1 ? x * y
                     : u->kind == 2 ? x < y
                                    : x * 0.5;
    }
    Py_DECREF(a);
    Py_XDECREF(b);
    return (PyObject *)r;
}
static PyObject *uf_reduce(PyObject *s, PyObject *const *args, Py_ssize_t n,
                           PyObject *kw) {
    Arr *a = arr_from(args[0]);
    if (!a)
        return NULL;
    double t = 0;
    for (Py_ssize_t i = 0; i < a->n; i++)
        t += a->data[i];
    Py_DECREF(a);
    return mk(t);
}
static PyMethodDef uf_m[] = {
    {"reduce", (PyCFunction)(void *)uf_reduce, METH_FASTCALL | METH_KEYWORDS},
    {0}};
static PyTypeObject Uf_T = {
    PyVarObject_HEAD_INIT(NULL, 0).tp_name = "arrays.ufunc",
    .tp_basicsize = sizeof(Uf),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_HAVE_VECTORCALL,
    .tp_call = PyVectorcall_Call,
    .tp_vectorcall_offset = offsetof(Uf, vc),
    .tp_methods = uf_m};
static PyObject *mkuf(int k, const char *name) {
    Uf *u = PyObject_New(Uf, &Uf_T);
    u->kind = k;
    u->name = name;
    u->vc = uf_call;
    return (PyObject *)u;
}

static PyObject *a_bin(PyObject *uf, PyObject *a, PyObject *b) {
    return PyObject_CallFunctionObjArgs(uf, a, b, NULL);
}
static PyObject *a_add(PyObject *a, PyObject *b) { return a_bin(uf_add, a, b); }
static PyObject *a_mul(PyObject *a, PyObject *b) { return a_bin(uf_mul, a, b); }
static PyObject *a_cmp(PyObject *a, PyObject *b, int op) {
    if (op == Py_LT)
        return a_bin(uf_less, a, b);
    Py_RETURN_NOTIMPLEMENTED;
}
static Py_ssize_t a_len(Arr *a) { return a->n; }
static PyObject *a_at(Arr *a, Py_ssize_t i) {
    if (i < 0 || i >= a->n) {
        PyErr_Format(PyExc_IndexError,
                     "index %zd is out of bounds for axis 0 with size %zd", i,
                     a->n);
        return NULL;
    }
    return mk(a->data[i]);
}
static PyObject *a_sub(Arr *a, PyObject *k) {
    if (PyLong_CheckExact(k)) {
        Py_ssize_t i = PyLong_AsSsize_t(k);
        if (i < 0)
            i += a->n;
        return a_at(a, i);
    }
    if (PyTuple_CheckExact(k) && PyTuple_GET_SIZE(k) == 2) {
        Py_ssize_t i = PyLong_AsSsize_t(PyTuple_GET_ITEM(k, 0)),
                   j = PyLong_AsSsize_t(PyTuple_GET_ITEM(k, 1));
        return a_at(a, i * 2 + j);
    }
    if (PySlice_Check(k)) {
        Py_ssize_t s, e, t, n;
        if (PySlice_Unpack(k, &s, &e, &t) < 0)
            return NULL;
        n = PySlice_AdjustIndices(a->n, &s, &e, t);
        Arr *r = (Arr *)Arr_T.tp_alloc(&Arr_T, 0);
        r->data = a->data + s;
        r->n = n;
        r->descr = Py_NewRef(the_descr);
        r->base = Py_NewRef(a);
        return (PyObject *)r;
    }
    PyErr_SetString(PyExc_IndexError, "bad");
    return NULL;
}
static int a_ass(Arr *a, PyObject *k, PyObject *v) {
    Py_ssize_t i = PyLong_AsSsize_t(k);
    double d;
    if (i < 0 || i >= a->n || !as_d(v, &d)) {
        PyErr_SetString(PyExc_IndexError, "bad");
        return -1;
    }
    a->data[i] = d;
    return 0;
}
static PyObject *a_iter(PyObject *a) { return PySeqIter_New(a); }
static PyObject *a_shape(Arr *a, void *c) { return Py_BuildValue("(n)", a->n); }
static PyObject *a_dtype(Arr *a, void *c) { return Py_NewRef(a->descr); }
static PyObject *a_sum(PyObject *a, PyObject *const *args, Py_ssize_t n,
                       PyObject *kw) {
    PyObject *v[4 + 8];
    v[0] = a;
    for (Py_ssize_t i = 0; i < n; i++)
        v[i + 1] = args[i];
    return PyObject_Vectorcall(py_sum, v, (size_t)(n + 1), kw);
}
static PyObject *a_max(PyObject *a, PyObject *u) {
    Arr *x = (Arr *)a;
    double t = x->data[0];
    for (Py_ssize_t i = 1; i < x->n; i++)
        if (x->data[i] > t)
            t = x->data[i];
    return mk(t);
}
static PyObject *a_tolist(PyObject *a, PyObject *u) {
    Arr *x = (Arr *)a;
    PyObject *l = PyList_New(x->n);
    for (Py_ssize_t i = 0; i < x->n; i++)
        PyList_SET_ITEM(l, i, PyFloat_FromDouble(x->data[i]));
    return l;
}
static PyNumberMethods a_nb = {.nb_add = a_add, .nb_multiply = a_mul};
static PySequenceMethods a_sq = {.sq_length = (lenfunc)a_len,
                                 .sq_item = (ssizeargfunc)a_at};
static PyMappingMethods a_mp = {.mp_length = (lenfunc)a_len,
                                .mp_subscript = (binaryfunc)a_sub,
                                .mp_ass_subscript = (objobjargproc)a_ass};
static PyMethodDef a_m[] = {
    {"sum", (PyCFunction)(void *)a_sum, METH_FASTCALL | METH_KEYWORDS},
    {"max", a_max, METH_NOARGS},
    {"tolist", a_tolist, METH_NOARGS},
    {0}};
static PyGetSetDef a_gs[] = {
    {"shape", (getter)a_shape}, {"dtype", (getter)a_dtype}, {0}};
static PyTypeObject Arr_T = {
    PyVarObject_HEAD_INIT(NULL, 0).tp_name = "arrays.ndarray",
    .tp_basicsize = sizeof(Arr),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_BASETYPE,
    .tp_dealloc = (destructor)arr_del,
    .tp_as_number = &a_nb,
    .tp_as_sequence = &a_sq,
    .tp_as_mapping = &a_mp,
    .tp_iter = a_iter,
    .tp_methods = a_m,
    .tp_getset = a_gs,
    .tp_richcompare = a_cmp,
    .tp_weaklistoffset = offsetof(Arr, weak)};

static PyObject *m_array(PyObject *m, PyObject *const *args, Py_ssize_t n,
                         PyObject *kw) {
    return (PyObject *)arr_from(args[0]);
}
static PyObject *m_zeros(PyObject *m, PyObject *a, PyObject *k) {
    static char *ks[] = {"shape", "dtype", NULL};
    Py_ssize_t n;
    PyObject *d = NULL;
    if (!PyArg_ParseTupleAndKeywords(a, k, "n|O", ks, &n, &d))
        return NULL;
    Arr *r = arr_make(n);
    for (Py_ssize_t i = 0; i < n; i++)
        r->data[i] = 0;
    return (PyObject *)r;
}
static PyObject *m_setsum(PyObject *m, PyObject *f) {
    Py_XSETREF(py_sum, Py_NewRef(f));
    Py_RETURN_NONE;
}
static PyObject *m_concat(PyObject *m, PyObject *t) {
    PyObject *f = PySequence_Fast(t, "seq");
    if (!f)
        return NULL;
    Py_ssize_t c = PySequence_Fast_GET_SIZE(f), tot = 0;
    for (Py_ssize_t i = 0; i < c; i++)
        tot += ((Arr *)PySequence_Fast_GET_ITEM(f, i))->n;
    Arr *r = arr_make(tot);
    tot = 0;
    for (Py_ssize_t i = 0; i < c; i++) {
        Arr *x = (Arr *)PySequence_Fast_GET_ITEM(f, i);
        memcpy(r->data + tot, x->data, x->n * 8);
        tot += x->n;
    }
    Py_DECREF(f);
    return (PyObject *)r;
}
static PyObject *kept[8];
static int nkept;
static PyObject *m_hold(PyObject *m, PyObject *u) {
    PyObject *l = PyList_New(3), *d = PyDict_New();
    for (int i = 0; i < 3; i++)
        PyList_SET_ITEM(l, i, PyUnicode_FromFormat("axis%d", i));
    PyDict_SetItemString(d, "axes", l);
    Py_DECREF(PyObject_Repr(d));
    kept[nkept++] = l;
    kept[nkept++] = d;
    Py_RETURN_NONE;
}
static PyMethodDef defs[] = {
    {"array", (PyCFunction)(void *)m_array, METH_FASTCALL | METH_KEYWORDS},
    {"zeros", (PyCFunction)(void *)m_zeros, METH_VARARGS | METH_KEYWORDS},
    {"hold", m_hold, METH_NOARGS},
    {"set_sum", m_setsum, METH_O},
    {"concat", m_concat, METH_O},
    {0}};
static struct PyModuleDef md = {PyModuleDef_HEAD_INIT, "arrays", 0, -1, defs};
PyMODINIT_FUNC PyInit_arrays(void) {
    if (PyType_Ready(&Gen_T) < 0 || PyType_Ready(&Fl_T) < 0)
        return NULL;
    F64_T.tp_base = &Fl_T;
    F64_T.tp_bases = PyTuple_Pack(2, &Fl_T, &PyFloat_Type);
    if (PyType_Ready(&F64_T) < 0 || PyType_Ready(&Descr_T) < 0 ||
        PyType_Ready(&Arr_T) < 0 || PyType_Ready(&Uf_T) < 0)
        return NULL;
    PyObject *m = PyModule_Create(&md);
    if (!m)
        return NULL;
    the_descr = (PyObject *)PyObject_New(Descr, &Descr_T);
    PyObject *cap = PyLong_FromLong(7000000);
    extobj = PyContextVar_New("handler", cap);
    uf_add = mkuf(0, "add");
    uf_mul = mkuf(1, "mul");
    uf_less = mkuf(2, "less");
    uf_sqrt = mkuf(3, "half");
    PyModule_AddObjectRef(m, "add", uf_add);
    PyModule_AddObjectRef(m, "half", uf_sqrt);
    PyModule_AddObjectRef(m, "ndarray", (PyObject *)&Arr_T);
    PyModule_AddObjectRef(m, "float64", (PyObject *)&F64_T);
    PyModule_AddObjectRef(m, "float64_t", the_descr);
    return m;
}
