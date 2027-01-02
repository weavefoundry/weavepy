/* What Cython 3 makes of `cdef class Gen` and of module functions: function
   objects of its own type, bound by PyMethod_New, called by vectorcall. */
#define PY_SSIZE_T_CLEAN
#include <Python.h>
#include <structmember.h>
typedef struct {
    PyCFunctionObject func;
    vectorcallfunc vc;
    PyObject *dict, *name, *qualname, *doc, *globals, *code, *closure,
        *classobj;
    void *defaults;
    int flags;
} CyF;
static PyTypeObject *CyT;
#define CCLASS 2
static PyObject *cy_vec_fk(PyObject *f, PyObject *const *args, size_t nargsf,
                           PyObject *kw) {
    CyF *c = (CyF *)f;
    PyMethodDef *d = c->func.m_ml;
    Py_ssize_t n = PyVectorcall_NARGS(nargsf);
    PyObject *self;
    if (c->flags & CCLASS) {
        if (n < 1) {
            PyErr_Format(PyExc_TypeError, "%.200s() needs an argument",
                         d->ml_name);
            return NULL;
        }
        self = args[0];
        args++;
        n--;
    } else
        self = c->func.m_self;
    return ((PyCFunctionFastWithKeywords)(void *)d->ml_meth)(self, args, n, kw);
}
static PyObject *cy_vec_no(PyObject *f, PyObject *const *args, size_t nargsf,
                           PyObject *kw) {
    CyF *c = (CyF *)f;
    PyMethodDef *d = c->func.m_ml;
    Py_ssize_t n = PyVectorcall_NARGS(nargsf);
    PyObject *self;
    if (kw && PyTuple_GET_SIZE(kw)) {
        PyErr_Format(PyExc_TypeError, "%.200s() takes no keyword arguments",
                     d->ml_name);
        return NULL;
    }
    if (c->flags & CCLASS) {
        self = args[0];
        args++;
        n--;
    } else
        self = c->func.m_self;
    if (n != 0) {
        PyErr_Format(PyExc_TypeError, "%.200s() takes no arguments (%zd given)",
                     d->ml_name, n);
        return NULL;
    }
    return d->ml_meth(self, NULL);
}
static PyObject *cy_vec_o(PyObject *f, PyObject *const *args, size_t nargsf,
                          PyObject *kw) {
    CyF *c = (CyF *)f;
    PyMethodDef *d = c->func.m_ml;
    Py_ssize_t n = PyVectorcall_NARGS(nargsf);
    PyObject *self;
    if (c->flags & CCLASS) {
        self = args[0];
        args++;
        n--;
    } else
        self = c->func.m_self;
    if (n != 1) {
        PyErr_Format(PyExc_TypeError,
                     "%.200s() takes exactly one argument (%zd given)",
                     d->ml_name, n);
        return NULL;
    }
    return d->ml_meth(self, args[0]);
}
static PyObject *cy_call(PyObject *f, PyObject *args,
                         PyObject *kw) { /* __Pyx_CyFunction_CallAsMethod */
    CyF *c = (CyF *)f;
    if (kw == NULL || PyDict_GET_SIZE(kw) == 0)
        return c->vc(f, &PyTuple_GET_ITEM(args, 0), PyTuple_GET_SIZE(args),
                     NULL);
    return PyVectorcall_Call(f, args, kw);
}
static PyObject *cy_get(PyObject *f, PyObject *self, PyObject *t) {
    if (!self)
        return Py_NewRef(f);
    return PyMethod_New(f, self);
}
static int cy_trav(CyF *c, visitproc visit, void *arg) {
    Py_VISIT(Py_TYPE(c));
    Py_VISIT(c->func.m_self);
    Py_VISIT(c->func.m_module);
    Py_VISIT(c->dict);
    return 0;
}
static void cy_dealloc(CyF *c) {
    PyTypeObject *t = Py_TYPE(c);
    PyObject_GC_UnTrack(c);
    if (c->func.m_weakreflist)
        PyObject_ClearWeakRefs((PyObject *)c);
    Py_CLEAR(c->func.m_self);
    Py_CLEAR(c->func.m_module);
    Py_CLEAR(c->dict);
    Py_CLEAR(c->name);
    PyObject_GC_Del(c);
    Py_DECREF(t);
}
static PyObject *cy_repr(CyF *c) {
    return PyUnicode_FromFormat("<cyfunction %U at %p>", c->name, (void *)c);
}
static PyObject *cy_name(CyF *c, void *u) { return Py_NewRef(c->name); }
static PyGetSetDef cy_gs[] = {{"__name__", (getter)cy_name}, {0}};
static PyMemberDef cy_mem[] = {
    {"__vectorcalloffset__", T_PYSSIZET, offsetof(CyF, vc), READONLY},
    {"__dictoffset__", T_PYSSIZET, offsetof(CyF, dict), READONLY},
    {"__weaklistoffset__", T_PYSSIZET, offsetof(CyF, func.m_weakreflist),
     READONLY},
    {0}};
static PyType_Slot cy_slots[] = {
    {Py_tp_dealloc, cy_dealloc}, {Py_tp_repr, cy_repr},
    {Py_tp_call, cy_call},       {Py_tp_traverse, cy_trav},
    {Py_tp_members, cy_mem},     {Py_tp_getset, cy_gs},
    {Py_tp_descr_get, cy_get},   {0}};
static PyType_Spec cy_spec = {
    "_cython_3_1_2.cython_function_or_method", sizeof(CyF), 0,
    Py_TPFLAGS_IMMUTABLETYPE | Py_TPFLAGS_METHOD_DESCRIPTOR |
        Py_TPFLAGS_HAVE_VECTORCALL | Py_TPFLAGS_DEFAULT | Py_TPFLAGS_HAVE_GC |
        Py_TPFLAGS_BASETYPE,
    cy_slots};
static PyObject *cy_new(PyMethodDef *d, int flags, PyObject *self) {
    CyF *c = PyObject_GC_New(CyF, CyT);
    if (!c)
        return NULL;
    memset((char *)c + sizeof(PyObject), 0, sizeof(CyF) - sizeof(PyObject));
    c->func.m_ml = d;
    c->func.m_self = Py_XNewRef(self);
    c->name = PyUnicode_InternFromString(d->ml_name);
    c->flags = flags;
    c->vc = d->ml_flags & METH_NOARGS ? cy_vec_no
            : d->ml_flags & METH_O    ? cy_vec_o
                                      : cy_vec_fk;
    c->func.vectorcall = c->vc;
    PyObject_GC_Track(c);
    return (PyObject *)c;
}

typedef struct {
    PyObject_HEAD PyObject *lock;
    double state;
    PyObject *call;
} Gen;
static PyObject *n_enter, *n_exit, *n_step, *n_size;
/* __Pyx_PyObject_FastCallDict / FastCall */
static PyObject *fast_call(PyObject *f, PyObject **args, size_t nargsf) {
    Py_ssize_t n = PyVectorcall_NARGS(nargsf);
    if (n == 0 && PyCFunction_CheckExact(f) &&
        PyCFunction_GET_FLAGS(f) & METH_NOARGS)
        return PyCFunction_GET_FUNCTION(f)(PyCFunction_GET_SELF(f), NULL);
    vectorcallfunc v = PyVectorcall_Function(f);
    if (v)
        return v(f, args, nargsf, NULL);
    if (n == 0) {
        PyObject *t = PyTuple_New(0), *r = PyObject_Call(f, t, NULL);
        Py_DECREF(t);
        return r;
    }
    return PyObject_VectorcallDict(f, args, n, NULL);
}
static PyObject *special(PyObject *o,
                         PyObject *name) { /* __Pyx_PyObject_LookupSpecial */
    PyTypeObject *t = Py_TYPE(o);
    PyObject *r = _PyType_Lookup(t, name);
    if (r) {
        descrgetfunc g = Py_TYPE(r)->tp_descr_get;
        if (!g)
            Py_INCREF(r);
        else
            r = g(r, o, (PyObject *)t);
    } else
        PyErr_SetObject(PyExc_AttributeError, name);
    return r;
}
static double step(Gen *g) {
    g->state = g->state * 0.5 + 0.25;
    return g->state;
}
static PyObject *g_locked(PyObject *s, PyObject *const *args, Py_ssize_t n,
                          PyObject *kw) { /* with self.lock: return step() */
    Gen *g = (Gen *)s;
    PyObject *x = special(g->lock, n_exit);
    if (!x)
        return NULL;
    PyObject *e = special(g->lock, n_enter);
    if (!e) {
        Py_DECREF(x);
        return NULL;
    }
    PyObject *self = NULL, *f = e;
    PyObject *cargs[4] = {NULL};
    int off = 1;
    if (PyMethod_Check(f) && (self = PyMethod_GET_SELF(f))) {
        PyObject *fn = PyMethod_GET_FUNCTION(f);
        Py_INCREF(self);
        Py_INCREF(fn);
        Py_DECREF(f);
        f = fn;
        cargs[0] = self;
        off = 0;
    }
    PyObject *r = fast_call(
        f, cargs + off, (1 - off) | (off ? PY_VECTORCALL_ARGUMENTS_OFFSET : 0));
    Py_XDECREF(self);
    Py_DECREF(f);
    if (!r) {
        Py_DECREF(x);
        return NULL;
    }
    Py_DECREF(r);
    double d;
    PyThreadState *ts = PyEval_SaveThread();
    d = step(g);
    PyEval_RestoreThread(ts);
    PyObject *nones = PyTuple_Pack(3, Py_None, Py_None, Py_None);
    r = PyObject_Call(x, nones, NULL);
    Py_DECREF(nones);
    Py_DECREF(x);
    if (!r)
        return NULL;
    Py_DECREF(r);
    return PyFloat_FromDouble(d);
}
static PyObject *g_random(PyObject *s, PyObject *const *args, Py_ssize_t n,
                          PyObject *kw) { /* def random(self, size=None) */
    PyObject *size = n > 0 ? args[0] : Py_None;
    if (kw && PyTuple_GET_SIZE(kw)) {
        if (PyTuple_GET_ITEM(kw, 0) != n_size &&
            !PyUnicode_Equal(PyTuple_GET_ITEM(kw, 0), n_size)) {
            PyErr_SetString(PyExc_TypeError, "unexpected keyword");
            return NULL;
        }
        size = args[n];
    }
    if (size == Py_None)
        return PyFloat_FromDouble(step((Gen *)s));
    Py_ssize_t k = PyNumber_AsSsize_t(size, PyExc_OverflowError);
    if (k == -1 && PyErr_Occurred())
        return NULL;
    PyObject *l = PyList_New(k);
    for (Py_ssize_t i = 0; l && i < k; i++)
        PyList_SET_ITEM(l, i, PyFloat_FromDouble(step((Gen *)s)));
    return l;
}
static PyObject *g_next(PyObject *s, PyObject *u) {
    return PyFloat_FromDouble(step((Gen *)s));
}
static PyObject *g_add(PyObject *s, PyObject *o) {
    return PyNumber_Add(((Gen *)s)->call, o);
}
static PyObject *
g_through(PyObject *s, PyObject *o) { /* self.step(o): a method call from C */
    PyObject *cargs[2] = {s, o};
    return PyObject_VectorcallMethod(n_step, cargs,
                                     2 | PY_VECTORCALL_ARGUMENTS_OFFSET, NULL);
}
static PyObject *
g_apply(PyObject *s,
        PyObject *f) { /* f(1.0), as Cython calls a Python function */
    PyObject *one = PyLong_FromLong(1), *cargs[2] = {NULL, one};
    PyObject *r = fast_call(f, cargs + 1, 1 | PY_VECTORCALL_ARGUMENTS_OFFSET);
    Py_DECREF(one);
    return r;
}
static PyMethodDef gm[] = {
    {"random", (PyCFunction)(void *)g_random, METH_FASTCALL | METH_KEYWORDS},
    {"locked", (PyCFunction)(void *)g_locked, METH_FASTCALL | METH_KEYWORDS},
    {"next", g_next, METH_NOARGS},
    {"step", g_add, METH_O},
    {"through", g_through, METH_O},
    {"apply", g_apply, METH_O},
    {0}};
static int g_trav(Gen *g, visitproc visit, void *arg) {
    Py_VISIT(g->lock);
    Py_VISIT(g->call);
    return 0;
}
static void g_dealloc(Gen *g) {
    PyObject_GC_UnTrack(g);
    Py_CLEAR(g->lock);
    Py_CLEAR(g->call);
    Py_TYPE(g)->tp_free((PyObject *)g);
}
static PyObject *g_new(PyTypeObject *t, PyObject *a, PyObject *k) {
    Gen *g = (Gen *)t->tp_alloc(t, 0);
    PyObject *l;
    if (!g)
        return NULL;
    if (!PyArg_ParseTuple(a, "O", &l)) {
        Py_DECREF(g);
        return NULL;
    }
    g->lock = Py_NewRef(l);
    g->call = PyLong_FromLong(1);
    return (PyObject *)g;
}
static PyTypeObject Gen_T = {
    PyVarObject_HEAD_INIT(NULL, 0).tp_name = "methods.Gen",
    .tp_basicsize = sizeof(Gen),
    .tp_dealloc = (destructor)g_dealloc,
    .tp_traverse = (traverseproc)g_trav,
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_HAVE_GC | Py_TPFLAGS_BASETYPE,
    .tp_new = g_new};
static PyMethodDef fdefs[] = {
    {"func", (PyCFunction)(void *)g_random, METH_FASTCALL | METH_KEYWORDS},
    {"one", g_add, METH_O},
    {0}};
static struct PyModuleDef md = {PyModuleDef_HEAD_INIT, "methods", 0, -1, NULL};
PyMODINIT_FUNC PyInit_methods(void) {
    PyObject *m = PyModule_Create(&md);
    if (!m)
        return NULL;
    n_enter = PyUnicode_InternFromString("__enter__");
    n_exit = PyUnicode_InternFromString("__exit__");
    n_step = PyUnicode_InternFromString("step");
    n_size = PyUnicode_InternFromString("size");
    CyT = (PyTypeObject *)PyType_FromModuleAndSpec(m, &cy_spec, NULL);
    if (!CyT)
        return NULL;
    if (PyType_Ready(&Gen_T) < 0)
        return NULL;
    for (PyMethodDef *d = gm; d->ml_name; d++) {
        PyObject *f = cy_new(d, CCLASS, NULL);
        if (!f || PyDict_SetItemString(Gen_T.tp_dict, d->ml_name, f) < 0)
            return NULL;
        Py_DECREF(f);
    }
    PyType_Modified(&Gen_T);
    PyModule_AddObjectRef(m, "Gen", (PyObject *)&Gen_T);
    PyObject *one = PyObject_CallFunction((PyObject *)&Gen_T, "O", Py_None);
    if (!one)
        return NULL;
    for (PyMethodDef *d = fdefs; d->ml_name; d++)
        PyModule_AddObject(m, d->ml_name, cy_new(d, 0, one));
    return m;
}
