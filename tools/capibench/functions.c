/* One C API function (or short idiom) at a time, in a C loop: functions.run_NAME(n).
 */
#define PY_SSIZE_T_CLEAN
#include <Python.h>
#include <structmember.h>
static PyObject *k1, *k2, *kmiss, *big, *f1, *list, *dict, *tup, *inst, *cls,
    *fn0, *fn1, *fnkw, *meth, *str1, *str2, *bytes1, *set1, *gen_cls, *smap,
    *ucs;
typedef struct {
    PyObject_HEAD PyObject *a;
    PyObject *b;
    long n;
} Node;
static int node_trav(Node *s, visitproc visit, void *arg) {
    Py_VISIT(s->a);
    Py_VISIT(s->b);
    return 0;
}
static int node_clear(Node *s) {
    Py_CLEAR(s->a);
    Py_CLEAR(s->b);
    return 0;
}
static void node_del(Node *s) {
    PyObject_GC_UnTrack(s);
    node_clear(s);
    Py_TYPE(s)->tp_free((PyObject *)s);
}
static PyMemberDef node_mem[] = {{"a", T_OBJECT, offsetof(Node, a), 0, NULL},
                                 {"n", T_LONG, offsetof(Node, n), 0, NULL},
                                 {0}};
static PyTypeObject Node_T = {
    PyVarObject_HEAD_INIT(NULL, 0).tp_name = "functions.Node",
    .tp_basicsize = sizeof(Node),
    .tp_flags = Py_TPFLAGS_DEFAULT | Py_TPFLAGS_HAVE_GC | Py_TPFLAGS_BASETYPE,
    .tp_dealloc = (destructor)node_del,
    .tp_traverse = (traverseproc)node_trav,
    .tp_clear = (inquiry)node_clear,
    .tp_members = node_mem,
    .tp_new = PyType_GenericNew};
typedef struct {
    PyObject_HEAD long n;
} Leaf;
static void leaf_del(PyObject *s) { Py_TYPE(s)->tp_free(s); }
static PyTypeObject Leaf_T = {
    PyVarObject_HEAD_INIT(NULL, 0).tp_name = "functions.Leaf",
    .tp_basicsize = sizeof(Leaf), .tp_flags = Py_TPFLAGS_DEFAULT,
    .tp_dealloc = leaf_del};
#define L(name, ...)                                                           \
    static PyObject *run_##name(PyObject *m, PyObject *arg) {                  \
        long n = PyLong_AsLong(arg);                                           \
        long t = 0;                                                            \
        for (long i = 0; i < n; i++) {                                         \
            __VA_ARGS__;                                                       \
        }                                                                      \
        if (PyErr_Occurred())                                                  \
            return NULL;                                                       \
        return PyLong_FromLong(t);                                             \
    }
#define T(e)                                                                   \
    {                                                                          \
        PyObject *r = (e);                                                     \
        if (!r)                                                                \
            return NULL;                                                       \
        t += Py_REFCNT(r) > 0;                                                 \
        Py_DECREF(r);                                                          \
    }
L(nothing, t += i)
L(dict_get, t += PyDict_GetItem(dict, k1) != NULL)
L(dict_getwe, t += PyDict_GetItemWithError(dict, k1) != NULL)
L(dict_getstr, t += PyDict_GetItemString(dict, "alpha") != NULL)
L(dict_getref, PyObject *r; t += PyDict_GetItemRef(dict, k1, &r); Py_XDECREF(r))
L(dict_miss, t += PyDict_GetItemWithError(dict, kmiss) != NULL)
L(dict_set, t += PyDict_SetItem(dict, k1, k2))
L(dict_setstr, t += PyDict_SetItemString(dict, "alpha", k2))
L(dict_has, t += PyDict_Contains(dict, k1))
L(dict_new, T(PyDict_New()))
L(dict_new2, PyObject *d = PyDict_New(); PyDict_SetItem(d, k1, k2);
  PyDict_SetItem(d, k2, k1); Py_DECREF(d))
L(dict_next, Py_ssize_t p = 0; PyObject * k, *v;
  while (PyDict_Next(dict, &p, &k, &v)) t++)
L(dict_size, t += PyDict_Size(dict))
L(dict_copy, T(PyDict_Copy(dict)))
L(dict_del, PyDict_SetItem(dict, kmiss, k1); PyDict_DelItem(dict, kmiss))
L(list_new, T(PyList_New(0)))
L(list_app, PyObject *l = PyList_New(0);
  for (int j = 0; j < 10; j++) PyList_Append(l, k1); Py_DECREF(l))
L(list_fill, PyObject *l = PyList_New(10);
  for (int j = 0; j < 10; j++) PyList_SET_ITEM(l, j, Py_NewRef(k1));
  Py_DECREF(l))
L(list_get, t += PyList_GetItem(list, 3) != NULL)
L(list_macro, for (Py_ssize_t j = 0; j < PyList_GET_SIZE(list); j++) t +=
              PyList_GET_ITEM(list, j) != NULL)
L(list_set, PyList_SetItem(list, 3, Py_NewRef(k1)))
L(list_size, t += PyList_Size(list))
L(list_tuple, T(PyList_AsTuple(list)))
L(tup_new, PyObject *l = PyTuple_New(3);
  for (int j = 0; j < 3; j++) PyTuple_SET_ITEM(l, j, Py_NewRef(k1));
  Py_DECREF(l))
L(tup_pack, T(PyTuple_Pack(2, k1, k2)))
L(tup_get, t += PyTuple_GetItem(tup, 0) != NULL)
L(build_ii, T(Py_BuildValue("(ii)", 1, 2)))
L(build_dict, T(Py_BuildValue("{s:i,s:d}", "a", 1, "b", 2.0)))
L(long_from, T(PyLong_FromLong(i + 100000)))
L(long_small, T(PyLong_FromLong(i & 127)))
L(long_as, t += PyLong_AsLong(big))
L(long_asss, t += PyLong_AsSsize_t(big))
L(float_from, T(PyFloat_FromDouble(i + 0.5)))
L(float_as, t += PyFloat_AsDouble(f1) > 0)
L(uni_from, T(PyUnicode_FromString("hello world")))
L(uni_froms, T(PyUnicode_FromStringAndSize("hello", 5)))
L(uni_intern, T(PyUnicode_InternFromString("alpha")))
L(uni_utf8, t += PyUnicode_AsUTF8(str1)[0])
L(uni_utf8f, PyObject *s = PyUnicode_FromString("hello world");
  t += PyUnicode_AsUTF8(s)[0]; Py_DECREF(s))
L(uni_eqa, t += PyUnicode_CompareWithASCIIString(str1, "hello") == 0)
L(uni_cmp, t += PyUnicode_Compare(str1, str2))
L(uni_len, t += PyUnicode_GetLength(str1))
L(uni_read, for (Py_ssize_t j = 0; j < PyUnicode_GET_LENGTH(str1); j++) t +=
            PyUnicode_READ_CHAR(str1, j))
L(uni_concat, T(PyUnicode_Concat(str1, str2)))
L(uni_format, T(PyUnicode_FromFormat("%s-%d", "abc", 42)))
L(uni_new, PyObject *s = PyUnicode_New(8, 127);
  memset(PyUnicode_1BYTE_DATA(s), 'x', 8); Py_DECREF(s))
L(uni_sub, T(PyUnicode_Substring(str1, 1, 4)))
L(bytes_from, T(PyBytes_FromStringAndSize("hello world", 11)))
L(bytes_as, t += PyBytes_AsString(bytes1)[0])
L(bytes_buf, char *p; Py_ssize_t z; PyBytes_AsStringAndSize(bytes1, &p, &z);
  t += z)
L(getattr, T(PyObject_GetAttr(inst, k1)))
L(getattrs, T(PyObject_GetAttrString(inst, "alpha")))
L(getattr_m, T(PyObject_GetAttr(inst, meth)))
L(getattr_t, T(PyObject_GetAttr(cls, meth)))
L(setattr, PyObject_SetAttr(inst, k1, k2))
L(setattrs, PyObject_SetAttrString(inst, "alpha", k2))
L(hasattr, t += PyObject_HasAttr(inst, kmiss))
L(optattr, PyObject *r; t += PyObject_GetOptionalAttr(inst, kmiss, &r))
L(call0, T(PyObject_CallNoArgs(fn0)))
L(call1, T(PyObject_CallOneArg(fn1, k1)))
L(callfa, T(PyObject_CallFunctionObjArgs(fn1, k1, NULL)))
L(callfs, T(PyObject_CallFunction(fn1, "O", k1)))
L(callobj, T(PyObject_CallObject(fn1, tup)))
L(callm, T(PyObject_CallMethodNoArgs(inst, meth)))
L(callms, T(PyObject_CallMethod(inst, "go", NULL)))
L(callcls, T(PyObject_CallNoArgs(cls)))
L(callkw, PyObject *kw = PyDict_New(); PyDict_SetItem(kw, k1, k2);
  PyObject *a = PyTuple_New(0); PyObject *r = PyObject_Call(fnkw, a, kw);
  Py_XDECREF(r); Py_DECREF(a); Py_DECREF(kw))
L(calltype, T(PyObject_CallOneArg((PyObject *)&PyUnicode_Type, big)))
L(callsm, T(PyObject_CallMethod(str1, "upper", NULL)))
L(
    iter, PyObject *it = PyObject_GetIter(list); PyObject * x;
    while ((x = PyIter_Next(it))) {
        t++;
        Py_DECREF(x);
    } Py_DECREF(it))
L(
    iterd, PyObject *it = PyObject_GetIter(dict); PyObject * x;
    while ((x = PyIter_Next(it))) {
        t++;
        Py_DECREF(x);
    } Py_DECREF(it))
L(
    iterg, PyObject *it = PyObject_CallNoArgs(gen_cls); PyObject * x;
    while ((x = PyIter_Next(it))) {
        t++;
        Py_DECREF(x);
    } Py_DECREF(it))
L(getitem, T(PyObject_GetItem(dict, k1)))
L(getiteml, PyObject *ix = PyLong_FromLong(2);
  PyObject *r = PyObject_GetItem(list, ix); t += r != NULL; Py_XDECREF(r);
  Py_DECREF(ix))
L(setitem, t += PyObject_SetItem(dict, k1, k2))
L(seqget, T(PySequence_GetItem(list, 2)))
L(seqfast, PyObject *s = PySequence_Fast(tup, "");
  t += PySequence_Fast_GET_SIZE(s); Py_DECREF(s))
L(seqlist, T(PySequence_List(tup)))
L(size, t += PyObject_Size(list))
L(rich, t += PyObject_RichCompareBool(big, f1, Py_LT))
L(richs, t += PyObject_RichCompareBool(str1, str2, Py_EQ))
L(hash, t += PyObject_Hash(str1) != 0)
L(truth, t += PyObject_IsTrue(list))
L(isinst, t += PyObject_IsInstance(inst, cls))
L(add, T(PyNumber_Add(big, big)))
L(addf, T(PyNumber_Multiply(f1, f1)))
L(str, T(PyObject_Str(big)))
L(repr, T(PyObject_Repr(str1)))
L(setadd, t += PySet_Add(set1, k1))
L(sethas, t += PySet_Contains(set1, k1))
L(err, PyErr_SetString(PyExc_KeyError, "x"); PyErr_Clear())
L(errocc, t += PyErr_Occurred() != NULL)
L(errmatch, PyErr_SetString(PyExc_KeyError, "x");
  t += PyErr_ExceptionMatches(PyExc_LookupError); PyErr_Clear())
L(errfetch, PyErr_SetNone(PyExc_ValueError);
  PyObject *e = PyErr_GetRaisedException(); PyErr_SetRaisedException(e);
  PyErr_Clear())
L(gcnew, Node *s = PyObject_GC_New(Node, &Node_T); s->a = Py_NewRef(k1);
  s->b = NULL; PyObject_GC_Track(s); Py_DECREF(s))
L(tpalloc, Node *s = (Node *)Node_T.tp_alloc(&Node_T, 0); s->a = Py_NewRef(k1);
  Py_DECREF(s))
L(objnew, Leaf *s = PyObject_New(Leaf, &Leaf_T); s->n = 1; Py_DECREF(s))
L(callnode, T(PyObject_CallNoArgs((PyObject *)&Node_T)))
L(gil, PyThreadState *s = PyEval_SaveThread(); PyEval_RestoreThread(s))
L(gilstate, PyGILState_STATE s = PyGILState_Ensure(); PyGILState_Release(s))
L(buffer, Py_buffer b; PyObject_GetBuffer(bytes1, &b, PyBUF_SIMPLE); t += b.len;
  PyBuffer_Release(&b))
L(argtuple, PyObject *a, *b; t += PyArg_ParseTuple(tup, "O|O", &a, &b))
L(capsule, PyObject *c = PyCapsule_New(&n, "x", NULL);
  t += PyCapsule_GetPointer(c, "x") != NULL; Py_DECREF(c))
L(import, T(PyImport_ImportModule("sys")))
L(slice, PyObject *s = PySlice_New(NULL, NULL, NULL); Py_DECREF(s))
L(mapkeys, T(PyMapping_Keys(dict)))
L(refs, Py_INCREF(k1); Py_DECREF(k1))
static PyObject *setup(PyObject *m, PyObject *ns) {
#define G(v, name)                                                             \
    v = PyDict_GetItemString(ns, name);                                        \
    if (!v) {                                                                  \
        PyErr_SetString(PyExc_KeyError, name);                                 \
        return NULL;                                                           \
    }                                                                          \
    Py_INCREF(v)
    G(k1, "k1");
    G(k2, "k2");
    G(kmiss, "kmiss");
    G(big, "big");
    G(f1, "f1");
    G(list, "list_");
    G(dict, "dict_");
    G(tup, "tup");
    G(inst, "inst");
    G(cls, "cls");
    G(fn0, "fn0");
    G(fn1, "fn1");
    G(fnkw, "fnkw");
    G(meth, "meth");
    G(str1, "str1");
    G(str2, "str2");
    G(bytes1, "bytes1");
    G(set1, "set1");
    G(gen_cls, "gen");
    Py_RETURN_NONE;
}
static PyMethodDef defs[] = {{"setup", setup, METH_O},
                             {"run_nothing", run_nothing, METH_O},
                             {"run_dict_get", run_dict_get, METH_O},
                             {"run_dict_getwe", run_dict_getwe, METH_O},
                             {"run_dict_getstr", run_dict_getstr, METH_O},
                             {"run_dict_getref", run_dict_getref, METH_O},
                             {"run_dict_miss", run_dict_miss, METH_O},
                             {"run_dict_set", run_dict_set, METH_O},
                             {"run_dict_setstr", run_dict_setstr, METH_O},
                             {"run_dict_has", run_dict_has, METH_O},
                             {"run_dict_new", run_dict_new, METH_O},
                             {"run_dict_new2", run_dict_new2, METH_O},
                             {"run_dict_next", run_dict_next, METH_O},
                             {"run_dict_size", run_dict_size, METH_O},
                             {"run_dict_copy", run_dict_copy, METH_O},
                             {"run_dict_del", run_dict_del, METH_O},
                             {"run_list_new", run_list_new, METH_O},
                             {"run_list_app", run_list_app, METH_O},
                             {"run_list_fill", run_list_fill, METH_O},
                             {"run_list_get", run_list_get, METH_O},
                             {"run_list_macro", run_list_macro, METH_O},
                             {"run_list_set", run_list_set, METH_O},
                             {"run_list_size", run_list_size, METH_O},
                             {"run_list_tuple", run_list_tuple, METH_O},
                             {"run_tup_new", run_tup_new, METH_O},
                             {"run_tup_pack", run_tup_pack, METH_O},
                             {"run_tup_get", run_tup_get, METH_O},
                             {"run_build_ii", run_build_ii, METH_O},
                             {"run_build_dict", run_build_dict, METH_O},
                             {"run_long_from", run_long_from, METH_O},
                             {"run_long_small", run_long_small, METH_O},
                             {"run_long_as", run_long_as, METH_O},
                             {"run_long_asss", run_long_asss, METH_O},
                             {"run_float_from", run_float_from, METH_O},
                             {"run_float_as", run_float_as, METH_O},
                             {"run_uni_from", run_uni_from, METH_O},
                             {"run_uni_froms", run_uni_froms, METH_O},
                             {"run_uni_intern", run_uni_intern, METH_O},
                             {"run_uni_utf8", run_uni_utf8, METH_O},
                             {"run_uni_utf8f", run_uni_utf8f, METH_O},
                             {"run_uni_eqa", run_uni_eqa, METH_O},
                             {"run_uni_cmp", run_uni_cmp, METH_O},
                             {"run_uni_len", run_uni_len, METH_O},
                             {"run_uni_read", run_uni_read, METH_O},
                             {"run_uni_concat", run_uni_concat, METH_O},
                             {"run_uni_format", run_uni_format, METH_O},
                             {"run_uni_new", run_uni_new, METH_O},
                             {"run_uni_sub", run_uni_sub, METH_O},
                             {"run_bytes_from", run_bytes_from, METH_O},
                             {"run_bytes_as", run_bytes_as, METH_O},
                             {"run_bytes_buf", run_bytes_buf, METH_O},
                             {"run_getattr", run_getattr, METH_O},
                             {"run_getattrs", run_getattrs, METH_O},
                             {"run_getattr_m", run_getattr_m, METH_O},
                             {"run_getattr_t", run_getattr_t, METH_O},
                             {"run_setattr", run_setattr, METH_O},
                             {"run_setattrs", run_setattrs, METH_O},
                             {"run_hasattr", run_hasattr, METH_O},
                             {"run_optattr", run_optattr, METH_O},
                             {"run_call0", run_call0, METH_O},
                             {"run_call1", run_call1, METH_O},
                             {"run_callfa", run_callfa, METH_O},
                             {"run_callfs", run_callfs, METH_O},
                             {"run_callobj", run_callobj, METH_O},
                             {"run_callm", run_callm, METH_O},
                             {"run_callms", run_callms, METH_O},
                             {"run_callcls", run_callcls, METH_O},
                             {"run_callkw", run_callkw, METH_O},
                             {"run_calltype", run_calltype, METH_O},
                             {"run_callsm", run_callsm, METH_O},
                             {"run_iter", run_iter, METH_O},
                             {"run_iterd", run_iterd, METH_O},
                             {"run_iterg", run_iterg, METH_O},
                             {"run_getitem", run_getitem, METH_O},
                             {"run_getiteml", run_getiteml, METH_O},
                             {"run_setitem", run_setitem, METH_O},
                             {"run_seqget", run_seqget, METH_O},
                             {"run_seqfast", run_seqfast, METH_O},
                             {"run_seqlist", run_seqlist, METH_O},
                             {"run_size", run_size, METH_O},
                             {"run_rich", run_rich, METH_O},
                             {"run_richs", run_richs, METH_O},
                             {"run_hash", run_hash, METH_O},
                             {"run_truth", run_truth, METH_O},
                             {"run_isinst", run_isinst, METH_O},
                             {"run_add", run_add, METH_O},
                             {"run_addf", run_addf, METH_O},
                             {"run_str", run_str, METH_O},
                             {"run_repr", run_repr, METH_O},
                             {"run_setadd", run_setadd, METH_O},
                             {"run_sethas", run_sethas, METH_O},
                             {"run_err", run_err, METH_O},
                             {"run_errocc", run_errocc, METH_O},
                             {"run_errmatch", run_errmatch, METH_O},
                             {"run_errfetch", run_errfetch, METH_O},
                             {"run_gcnew", run_gcnew, METH_O},
                             {"run_tpalloc", run_tpalloc, METH_O},
                             {"run_objnew", run_objnew, METH_O},
                             {"run_callnode", run_callnode, METH_O},
                             {"run_gil", run_gil, METH_O},
                             {"run_gilstate", run_gilstate, METH_O},
                             {"run_buffer", run_buffer, METH_O},
                             {"run_argtuple", run_argtuple, METH_O},
                             {"run_capsule", run_capsule, METH_O},
                             {"run_import", run_import, METH_O},
                             {"run_slice", run_slice, METH_O},
                             {"run_mapkeys", run_mapkeys, METH_O},
                             {"run_refs", run_refs, METH_O},
                             {0}};
static struct PyModuleDef mod = {PyModuleDef_HEAD_INIT, "functions", NULL, -1,
                                 defs};
PyMODINIT_FUNC PyInit_functions(void) {
    if (PyType_Ready(&Node_T) < 0 || PyType_Ready(&Leaf_T) < 0)
        return NULL;
    return PyModule_Create(&mod);
}
