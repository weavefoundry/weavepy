//! Guarded protocol-4/5 encoding and decoding of built-in pickle data and of
//! instances of plain classes.
//!
//! Decoding builds the result in one pass and publishes it only once the
//! whole stream has been accepted. Cycles, deep graphs, custom
//! reconstruction, and unsupported or malformed input drop everything built
//! so far, which runs no Python code, and return to the existing unpickler.
//!
//! Classes are resolved from `sys.modules` by plain dictionary probes, and
//! `NEWOBJ` and `BUILD` are accepted only for classes whose type metadata
//! proves that the unpickler would call `object.__new__`, update `__dict__`,
//! and fill `__slots__` members without reaching any Python hook.

pub(super) mod classes;
mod decode_general;
mod encode;
mod lanes;

use crate::shared_value::{SharedSlice, SharedStr};
use num_bigint::BigInt;
use weavepy_compiler::CodeObject;

use crate::error::RuntimeError;
use crate::import::ModuleCache;
use crate::object::{BuiltinFn, DictData, DictKey, DictMap, Object, PyFunction, PyModule, StrKey};
use crate::sync::{Rc, RefCell, Weak};
use crate::types::TypeObject;

struct FunctionGuard {
    function: Weak<PyFunction>,
    code: Weak<CodeObject>,
}

/// Whether a guard that last proved all its functions at `proven` (a
/// [`crate::rare_events::func_edits`] count) still has them unchanged: no
/// function's code or defaults changed since. Such a guard checks only
/// which functions its classes and tables hold, not each one's code.
#[inline]
fn proven_edits(proven: &std::sync::atomic::AtomicU64) -> (bool, u64) {
    let edits = crate::rare_events::func_edits();
    (
        proven.load(std::sync::atomic::Ordering::Relaxed) == edits,
        edits,
    )
}

impl FunctionGuard {
    fn new(value: &Object) -> Option<Self> {
        let Object::Function(function) = value else {
            return None;
        };
        let guard = Self {
            function: Rc::downgrade(function),
            code: Rc::downgrade(&function.code.borrow()),
        };
        guard.holds(value).then_some(guard)
    }

    fn holds(&self, value: &Object) -> bool {
        let Object::Function(function) = value else {
            return false;
        };
        Rc::as_ptr(function) == self.function.as_ptr() && self.holds_function(function)
    }

    /// Whether `value` is the guarded function, for a guard that proved
    /// every function unchanged since the last function edit (see
    /// [`proven_edits`]). (The guard's weak reference keeps the function's
    /// allocation, so no other function can live at its address.)
    #[inline]
    fn is_same(&self, value: &Object) -> bool {
        matches!(value, Object::Function(function) if Rc::as_ptr(function) == self.function.as_ptr())
    }

    /// Whether the guarded function is still alive and unchanged.
    fn holds_live(&self) -> bool {
        if self.function.strong_count() == 0 {
            return false;
        }
        // SAFETY: a live strong count keeps the function allocated, and
        // nothing here can release it.
        self.holds_function(unsafe { &*self.function.as_ptr() })
    }

    /// `function` (the guarded one) still runs the guarded code with its
    /// compiled defaults.
    fn holds_function(&self, function: &PyFunction) -> bool {
        if Rc::as_ptr(&function.code.borrow()) != self.code.as_ptr() {
            return false;
        }
        // Only an assignment to `__defaults__` or `__kwdefaults__` raises
        // the flag, so the common function skips the slot probes.
        if !function.defaults_maybe_overridden() {
            return true;
        }
        let slots = function.slots().borrow();
        !slots.contains_key(&StrKey("__defaults__"))
            && !slots.contains_key(&StrKey("__kwdefaults__"))
    }
}

/// Module-level Python functions that the full engine calls for instances.
struct ModuleFunctionsGuard {
    dict: Weak<RefCell<DictData>>,
    /// Where `sys.modules` lists the module.
    listed: classes::Near,
    functions: Vec<(&'static str, classes::Near, FunctionGuard)>,
}

impl ModuleFunctionsGuard {
    fn new(module: &Object, names: &[&'static str]) -> Option<Self> {
        let Object::Module(module) = module else {
            return None;
        };
        let functions = {
            let dict = module.dict.borrow();
            names
                .iter()
                .map(|name| {
                    let function = classes::pure_get(&dict, name)??;
                    Some((*name, classes::Near::new(0), FunctionGuard::new(&function)?))
                })
                .collect::<Option<Vec<_>>>()?
        };
        Some(Self {
            dict: Rc::downgrade(&module.dict),
            listed: classes::Near::new(0),
            functions,
        })
    }

    fn holds(&self, dict: &DictData) -> bool {
        self.functions.iter().all(|(name, near, guard)| {
            matches!(classes::get_near(dict, name, near), Some(Some(value)) if guard.holds(&value))
        })
    }
}

struct BuiltinGuard(Weak<BuiltinFn>, classes::Near);

impl BuiltinGuard {
    fn new(dict: &DictData, name: &str) -> Option<Self> {
        let Object::Builtin(function) = classes::pure_get(dict, name)?? else {
            return None;
        };
        Some(Self(Rc::downgrade(&function), classes::Near::new(0)))
    }

    fn holds(&self, dict: &DictData, name: &str) -> bool {
        matches!(
            classes::get_near(dict, name, &self.1),
            Some(Some(Object::Builtin(function))) if Rc::as_ptr(&function) == self.0.as_ptr()
        )
    }
}

/// Interpreter-wide state that a class lookup depends on. The Python engine
/// calls `__import__` and reads `sys.modules` for every global.
struct ImportGuard {
    sys: Weak<RefCell<DictData>>,
    builtins: Weak<RefCell<DictData>>,
    import: BuiltinGuard,
    intern: BuiltinGuard,
}

impl ImportGuard {
    fn new(sys: &Object, builtins: &Object) -> Option<Self> {
        let (Object::Module(sys), Object::Module(builtins)) = (sys, builtins) else {
            return None;
        };
        Some(Self {
            import: BuiltinGuard::new(&builtins.dict.borrow(), "__import__")?,
            intern: BuiltinGuard::new(&sys.dict.borrow(), "intern")?,
            sys: Rc::downgrade(&sys.dict),
            builtins: Rc::downgrade(&builtins.dict),
        })
    }

    /// `sys.modules`, when nothing can observe or redirect a class lookup.
    fn modules(&self) -> Option<Rc<RefCell<DictData>>> {
        if !classes::ambient_state_is_plain()
            || !self
                .import
                .holds(&self.builtins.upgrade()?.borrow(), "__import__")
        {
            return None;
        }
        let sys = self.sys.upgrade()?;
        let sys = sys.borrow();
        if !self.intern.holds(&sys, "intern") {
            return None;
        }
        static MODULES: classes::Near = classes::Near::new(0);
        let Object::Dict(modules) = classes::get_near(&sys, "modules", &MODULES)?? else {
            return None;
        };
        Some(modules)
    }
}

struct LoadsInstances {
    imports: ImportGuard,
    pickle: ModuleFunctionsGuard,
    /// `copyreg._reconstructor` and `_codecs.encode`, the two functions a
    /// stream below protocol 3 calls with REDUCE for an instance and for
    /// `bytes`.
    reduce: Option<[ModuleFunctionsGuard; 2]>,
}

impl LoadsInstances {
    fn new(args: &[Object]) -> Option<Self> {
        let [sys, builtins, pickle, rest @ ..] = args else {
            return None;
        };
        let reduce = match rest {
            [copyreg, codecs] => (|| {
                Some([
                    ModuleFunctionsGuard::new(copyreg, &["_reconstructor"])?,
                    ModuleFunctionsGuard::new(codecs, &["encode"])?,
                ])
            })(),
            _ => None,
        };
        Some(Self {
            imports: ImportGuard::new(sys, builtins)?,
            pickle: ModuleFunctionsGuard::new(pickle, &["_getattribute"])?,
            reduce,
        })
    }

    fn context(&self) -> Option<DecodeContext> {
        let modules = self.imports.modules()?;
        let pickle = self.pickle.dict.upgrade()?;
        let pickle = pickle.borrow();
        if !self.pickle.holds(&pickle) {
            return None;
        }
        let forward = compat_mappings(&pickle, ["NAME_MAPPING", "IMPORT_MAPPING"]);
        // Each function still the one its module holds under its name, and
        // the module still the one `sys.modules` lists.
        let listed = |name: &str, guard: &ModuleFunctionsGuard| {
            let Some(Some(Object::Module(module))) =
                classes::get_near(&modules.borrow(), name, &guard.listed)
            else {
                return false;
            };
            Rc::as_ptr(&module.dict) == guard.dict.as_ptr() && guard.holds(&module.dict.borrow())
        };
        let reduce = self.reduce.as_ref().is_some_and(|[copyreg, codecs]| {
            listed("copyreg", copyreg) && listed("_codecs", codecs)
        });
        Some(DecodeContext {
            modules,
            forward,
            reduce,
        })
    }
}

struct DumpsInstances {
    imports: ImportGuard,
    pickle: ModuleFunctionsGuard,
    copyreg: ModuleFunctionsGuard,
    /// `copyreg._reduce_ex` and `_reconstructor` (an instance below
    /// protocol 2) and `_codecs.encode` (`bytes` below protocol 3).
    reduce: Option<[ModuleFunctionsGuard; 2]>,
}

impl DumpsInstances {
    fn new(args: &[Object]) -> Option<Self> {
        let [sys, builtins, pickle, copyreg, rest @ ..] = args else {
            return None;
        };
        let reduce = match rest {
            [codecs] => (|| {
                Some([
                    ModuleFunctionsGuard::new(copyreg, &["_reduce_ex", "_reconstructor"])?,
                    ModuleFunctionsGuard::new(codecs, &["encode"])?,
                ])
            })(),
            _ => None,
        };
        Some(Self {
            reduce,
            imports: ImportGuard::new(sys, builtins)?,
            pickle: ModuleFunctionsGuard::new(pickle, &["whichmodule", "_getattribute"])?,
            copyreg: ModuleFunctionsGuard::new(
                copyreg,
                &[
                    "_reduce_newobj",
                    "_default_getstate",
                    "_slotnames",
                    "_lookup_special",
                    "__newobj__",
                ],
            )?,
        })
    }

    fn context(&self) -> Option<encode::InstanceContext> {
        let modules = self.imports.modules()?;
        if !self.copyreg.holds(&self.copyreg.dict.upgrade()?.borrow()) {
            return None;
        }
        let pickle = self.pickle.dict.upgrade()?;
        let pickle = pickle.borrow();
        if !self.pickle.holds(&pickle) {
            return None;
        }
        // `save` reads the module's `dispatch_table`, and `save_global`
        // prefers a registered extension code to a class reference.
        static NEAR: [classes::Near; 2] = [const { classes::Near::new(0) }; 2];
        let Object::Dict(dispatch_table) = classes::get_near(&pickle, "dispatch_table", &NEAR[0])??
        else {
            return None;
        };
        let Object::Dict(extensions) =
            classes::get_near(&pickle, "_extension_registry", &NEAR[1])??
        else {
            return None;
        };
        if !extensions.borrow().is_empty() {
            return None;
        }
        let reverse = compat_mappings(&pickle, ["REVERSE_NAME_MAPPING", "REVERSE_IMPORT_MAPPING"]);
        // The function `name` of the module `sys.modules` lists as
        // `module`, when both are the guarded ones.
        let listed = |module: &str, guard: &ModuleFunctionsGuard, name: &str| -> Option<Object> {
            let Object::Module(found) =
                classes::get_near(&modules.borrow(), module, &guard.listed)??
            else {
                return None;
            };
            let dict = found.dict.borrow();
            if Rc::as_ptr(&found.dict) != guard.dict.as_ptr() || !guard.holds(&dict) {
                return None;
            }
            let near = guard.functions.iter().find(|(held, _, _)| *held == name);
            classes::get_near(&dict, name, &near?.1)?
        };
        let (mut reconstructor, mut encode) = (None, None);
        if let Some([copyreg, codecs]) = &self.reduce {
            reconstructor = listed("copyreg", copyreg, "_reconstructor");
            // (The pickler calls `codecs.encode`, which must be the
            // function `_codecs` holds.)
            encode = listed("_codecs", codecs, "encode").filter(|encode| {
                static NEAR: [classes::Near; 2] = [const { classes::Near::new(0) }; 2];
                let Some(Some(Object::Module(codecs))) =
                    classes::get_near(&pickle, "codecs", &NEAR[0])
                else {
                    return false;
                };
                let held = classes::get_near(&codecs.dict.borrow(), "encode", &NEAR[1]);
                matches!(held, Some(Some(held)) if held.is_same(encode))
            });
        }
        Some(encode::InstanceContext {
            modules,
            dispatch_table,
            reverse,
            reconstructor,
            encode,
        })
    }
}

/// Two of `_compat_pickle`'s mapping dictionaries, read through the
/// `pickle` module's own reference to that module (`pickle`: its
/// namespace). `None` when either isn't a plain dictionary there.
fn compat_mappings(pickle: &DictData, names: [&str; 2]) -> Option<[Rc<RefCell<DictData>>; 2]> {
    static COMPAT: classes::Near = classes::Near::new(0);
    // (Two for each pair: what loads and what dumps read.)
    static NEAR: [classes::Near; 4] = [const { classes::Near::new(0) }; 4];
    let near = usize::from(names[0].starts_with("REVERSE")) * 2;
    let Object::Module(compat) = classes::get_near(pickle, "_compat_pickle", &COMPAT)?? else {
        return None;
    };
    let compat = compat.dict.borrow();
    let get = |at: usize| match classes::get_near(&compat, names[at], &NEAR[near + at])?? {
        Object::Dict(mapping) => Some(mapping),
        _ => None,
    };
    Some([get(0)?, get(1)?])
}

struct UnpicklerGuard {
    class: Weak<TypeObject>,
    version: u64,
    init: FunctionGuard,
    load: FunctionGuard,
    find_class: Option<FunctionGuard>,
    dispatch: Weak<RefCell<DictData>>,
    entries: Vec<(u8, FunctionGuard)>,
    /// The function-edit count at which every guarded function last held.
    proven: std::sync::atomic::AtomicU64,
    /// The dispatch table's mutation stamp when its entries last matched.
    dispatch_stamp: std::sync::atomic::AtomicU64,
}

impl UnpicklerGuard {
    fn new(class: &Rc<TypeObject>) -> Option<Self> {
        let Object::Dict(dispatch) = class.lookup("dispatch")? else {
            return None;
        };
        let entries = dispatch
            .borrow()
            .iter()
            .map(|(key, value)| {
                let Object::Int(key) = key.0 else {
                    return None;
                };
                Some((u8::try_from(key).ok()?, FunctionGuard::new(value)?))
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            class: Rc::downgrade(class),
            version: class.attr_version.get(),
            init: FunctionGuard::new(&class.lookup("__init__")?)?,
            load: FunctionGuard::new(&class.lookup("load")?)?,
            // Without this guard, streams that name classes keep the
            // existing unpickler.
            find_class: class
                .lookup("find_class")
                .and_then(|function| FunctionGuard::new(&function)),
            dispatch: Rc::downgrade(&dispatch),
            entries,
            proven: std::sync::atomic::AtomicU64::new(u64::MAX),
            dispatch_stamp: std::sync::atomic::AtomicU64::new(u64::MAX),
        })
    }

    fn matches_class(&self, class: &Rc<TypeObject>) -> bool {
        Rc::as_ptr(class) == self.class.as_ptr() && class.attr_version.peek() == self.version
    }

    /// Whether the functions that a stream of `opcodes` would run are still
    /// the guarded ones, with their guarded code and defaults. Checked once
    /// the stream proves supported, after [`Self::matches_class`]: an
    /// unchanged class version (which every change to the class or its
    /// bases advances) proves that `__init__`, `load`, and `find_class`
    /// still resolve to the guarded functions.
    fn holds(&self, opcodes: &Opcodes) -> bool {
        // (STACK_GLOBAL and GLOBAL need a guarded `find_class` either way.)
        let global = opcodes.contains(STACK_GLOBAL) || opcodes.contains(GLOBAL);
        if global && self.find_class.is_none() {
            return false;
        }
        let (proven, edits) = proven_edits(&self.proven);
        // (A table whose entries changed may still hold every function
        // this stream runs.)
        if proven && self.same_dispatch(true, |guard, value| guard.is_same(value)) {
            return true;
        }
        // Every function checked at once proves them all until the next
        // function edit; otherwise only the ones this stream runs count.
        if self.init.holds_live()
            && self.load.holds_live()
            && self
                .find_class
                .as_ref()
                .is_none_or(FunctionGuard::holds_live)
            && self.same_dispatch(false, FunctionGuard::holds)
        {
            self.proven
                .store(edits, std::sync::atomic::Ordering::Relaxed);
            return true;
        }
        self.holds_for(opcodes)
    }

    /// The dispatch table still maps the guarded opcodes, in order, to
    /// functions `same` accepts. With `proven`, an unchanged table (its
    /// mutation stamp the one it had when its entries last matched) is
    /// taken as it is.
    fn same_dispatch(&self, proven: bool, same: impl Fn(&FunctionGuard, &Object) -> bool) -> bool {
        let Some(dispatch) = self.dispatch.upgrade() else {
            return false;
        };
        let dispatch = dispatch.borrow();
        let stamp = dispatch.mutation_stamp();
        if proven
            && stamp
                == self
                    .dispatch_stamp
                    .load(std::sync::atomic::Ordering::Relaxed)
        {
            return true;
        }
        let holds = dispatch.len() == self.entries.len()
            && dispatch
                .iter()
                .zip(&self.entries)
                .all(|((key, value), (opcode, guard))| {
                    matches!(key.0, Object::Int(current) if current == i64::from(*opcode))
                        && same(guard, value)
                });
        if holds {
            self.dispatch_stamp
                .store(stamp, std::sync::atomic::Ordering::Relaxed);
        }
        holds
    }

    /// [`Self::holds`] checked for only the functions a stream of
    /// `opcodes` runs.
    fn holds_for(&self, opcodes: &Opcodes) -> bool {
        if !self.init.holds_live() || !self.load.holds_live() {
            return false;
        }
        // STACK_GLOBAL and GLOBAL are the only supported instructions that
        // call a method outside the dispatch table.
        if (opcodes.contains(STACK_GLOBAL) || opcodes.contains(GLOBAL))
            && !self
                .find_class
                .as_ref()
                .is_some_and(FunctionGuard::holds_live)
        {
            return false;
        }
        let Some(dispatch) = self.dispatch.upgrade() else {
            return false;
        };
        let dispatch = dispatch.borrow();
        // Keep the dispatch table's shape check, but only inspect function
        // code/defaults for instructions the validated stream executes. An
        // unused handler cannot affect the result. This avoids activating
        // the global PEP 509 registry and locking every dict mutation.
        dispatch.len() == self.entries.len()
            && dispatch
                .iter()
                .zip(&self.entries)
                .all(|((key, value), (opcode, guard))| {
                    matches!(key.0, Object::Int(current) if current == i64::from(*opcode))
                        && (!opcodes.contains(*opcode) || guard.holds(value))
                })
    }
}

pub fn build(_cache: &ModuleCache) -> Rc<PyModule> {
    let factory = Object::Builtin(Rc::new(BuiltinFn {
        name: "make_loads",
        binds_instance: false,
        call: Box::new(make_loads),
        call_kw: None,
    }));
    crate::descr_registry::register_module(&factory, "_weave_pickle");
    let mut dict = DictData::default();
    dict.insert(
        DictKey(Object::from_static("__name__")),
        Object::from_static("_weave_pickle"),
    );
    dict.insert(DictKey(Object::from_static("make_loads")), factory);
    let factory = Object::Builtin(Rc::new(BuiltinFn {
        name: "make_dumps",
        binds_instance: false,
        call: Box::new(make_dumps),
        call_kw: None,
    }));
    crate::descr_registry::register_module(&factory, "_weave_pickle");
    dict.insert(DictKey(Object::from_static("make_dumps")), factory);
    let factory = Object::Builtin(Rc::new(BuiltinFn {
        name: "make_front",
        binds_instance: false,
        call: Box::new(make_front),
        call_kw: None,
    }));
    crate::descr_registry::register_module(&factory, "_weave_pickle");
    dict.insert(DictKey(Object::from_static("make_front")), factory);
    let factory = Object::Builtin(Rc::new(BuiltinFn {
        name: "make_lane",
        binds_instance: false,
        call: Box::new(lanes::make_lane),
        call_kw: None,
    }));
    crate::descr_registry::register_module(&factory, "_weave_pickle");
    dict.insert(DictKey(Object::from_static("make_lane")), factory);
    Rc::new(PyModule {
        name: "_weave_pickle".to_owned(),
        filename: None,
        dict: Rc::new(RefCell::new(dict)),
    })
}

/// `make_front(kind, native, cls, full, rest[, aux])`: `_pickle.dumps`
/// (`kind` "dumps"), `_pickle.loads` ("loads"), `_pickle.dump` ("dump")
/// or `_pickle.load` ("load") as a built-in function, as CPython's are. A call the native `try_dumps`/`try_loads` (`native`, made
/// for the pickler or unpickler class `cls`) encodes or decodes returns its
/// result with no Python frame; one it declines runs the Python function
/// `rest` (the same signature, without the native attempt), and a call it
/// can't read the arguments of runs `full` (which reports them). The
/// functions are held weakly, as the guards hold theirs, so no reference
/// cycle hides in the closure; the module keeps them.
fn make_front(args: &[Object]) -> Result<Object, RuntimeError> {
    let (args, aux) = match args {
        [args @ .., Object::Function(aux)] if args.len() == 5 => (args, Some(aux)),
        args => (args, None),
    };
    let [Object::Str(kind), Object::Builtin(native), Object::Type(cls), Object::Function(full), Object::Function(rest)] =
        args
    else {
        return Ok(Object::None);
    };
    let loads = match kind.as_ref() {
        "dumps" => false,
        "loads" => true,
        // `dump` and `load`: the file's side too (see `lanes::FileFront`).
        "dump" | "load" => {
            let loads = kind.as_ref() == "load";
            let front = Rc::new(lanes::FileFront {
                loads,
                ascii: Object::from_static("ASCII"),
                strict: Object::from_static("strict"),
                native: native.clone(),
                cls: Rc::downgrade(cls),
                full: Rc::downgrade(full),
                rest: Rc::downgrade(rest),
                aux: aux.map(Rc::downgrade),
            });
            let kw = front.clone();
            let b = Object::Builtin(Rc::new(BuiltinFn {
                name: if loads { "load" } else { "dump" },
                binds_instance: false,
                call: Box::new(move |a: &[Object]| front.call(a, &[])),
                call_kw: Some(Box::new(move |a: &[Object], k: &[(String, Object)]| {
                    kw.call(a, k)
                })),
            }));
            crate::descr_registry::register_module(&b, "_pickle");
            return Ok(b);
        }
        _ => return Ok(Object::None),
    };
    let front = Rc::new(Front {
        loads,
        ascii: Object::from_static("ASCII"),
        strict: Object::from_static("strict"),
        native: native.clone(),
        cls: Rc::downgrade(cls),
        full: Rc::downgrade(full),
        rest: Rc::downgrade(rest),
    });
    let kw = front.clone();
    let b = Object::Builtin(Rc::new(BuiltinFn {
        name: if loads { "loads" } else { "dumps" },
        binds_instance: false,
        call: Box::new(move |a: &[Object]| front.call(a, &[])),
        call_kw: Some(Box::new(move |a: &[Object], k: &[(String, Object)]| {
            kw.call(a, k)
        })),
    }));
    crate::descr_registry::register_module(&b, "_pickle");
    Ok(b)
}

struct Front {
    loads: bool,
    /// `loads`'s default `encoding` and `errors`, made once.
    ascii: Object,
    strict: Object,
    native: Rc<BuiltinFn>,
    cls: Weak<TypeObject>,
    full: Weak<PyFunction>,
    rest: Weak<PyFunction>,
}

impl Front {
    fn call(&self, args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
        let Some(cls) = self.cls.upgrade() else {
            return self.fall_back(&self.full, args, kwargs);
        };
        let result = if self.loads {
            self.loads_args(args, kwargs, cls)
                .map(|a| (self.native.call)(&a))
        } else {
            Self::dumps_args(args, kwargs, cls).map(|a| (self.native.call)(&a))
        };
        let Some(result) = result else {
            return self.fall_back(&self.full, args, kwargs);
        };
        match (result?, self.loads) {
            (Object::None, _) => self.fall_back(&self.rest, args, kwargs),
            (Object::Tuple(t), true) if t.len() == 1 => Ok(t[0].clone()),
            (Object::Tuple(_), true) => self.fall_back(&self.rest, args, kwargs),
            (encoded, _) => Ok(encoded),
        }
    }

    /// `try_dumps`'s arguments for `dumps(obj, protocol=None, *,
    /// fix_imports=True, buffer_callback=None)`: a `bool` flag and no
    /// buffer callback only.
    fn dumps_args(
        args: &[Object],
        kwargs: &[(String, Object)],
        cls: Rc<TypeObject>,
    ) -> Option<[Object; 5]> {
        let (obj, mut protocol) = match args {
            [obj] => (obj, None),
            [obj, protocol] => (obj, Some(protocol.clone())),
            _ => return None,
        };
        let mut fix_imports = Object::Bool(true);
        for (name, value) in kwargs {
            match name.as_str() {
                "protocol" if protocol.is_none() => protocol = Some(value.clone()),
                "fix_imports" if matches!(value, Object::Bool(_)) => fix_imports = value.clone(),
                "buffer_callback" if matches!(value, Object::None) => {}
                _ => return None,
            }
        }
        Some([
            obj.clone(),
            Object::Type(cls),
            protocol.unwrap_or(Object::None),
            fix_imports,
            Object::None,
        ])
    }

    /// `try_loads`'s arguments for `loads(data, /, *, fix_imports=True,
    /// encoding="ASCII", errors="strict", buffers=None)`.
    fn loads_args(
        &self,
        args: &[Object],
        kwargs: &[(String, Object)],
        cls: Rc<TypeObject>,
    ) -> Option<[Object; 6]> {
        let [data] = args else {
            return None;
        };
        let mut fix_imports = Object::Bool(true);
        let mut encoding = self.ascii.clone();
        let mut errors = self.strict.clone();
        for (name, value) in kwargs {
            match (name.as_str(), value) {
                ("fix_imports", Object::Bool(_)) => fix_imports = value.clone(),
                ("encoding", Object::Str(_)) => encoding = value.clone(),
                ("errors", Object::Str(_)) => errors = value.clone(),
                ("buffers", Object::None) => {}
                _ => return None,
            }
        }
        Some([
            data.clone(),
            Object::Type(cls),
            fix_imports,
            encoding,
            errors,
            Object::None,
        ])
    }

    fn fall_back(
        &self,
        f: &Weak<PyFunction>,
        args: &[Object],
        kwargs: &[(String, Object)],
    ) -> Result<Object, RuntimeError> {
        let f = f
            .upgrade()
            .ok_or_else(|| crate::error::type_error("the pickle module was torn down"))?;
        let ptr = crate::vm_singletons::current_interpreter_ptr()
            .ok_or_else(|| crate::error::type_error("no active interpreter"))?;
        // SAFETY: published by the enclosing VM frame on this thread.
        unsafe { &mut *ptr }.call_object(Object::Function(f), args, kwargs)
    }
}

#[allow(clippy::unnecessary_wraps)]
fn make_loads(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Type(class), modules @ ..] = args else {
        return Ok(Object::None);
    };
    let Some(guard) = UnpicklerGuard::new(class) else {
        return Ok(Object::None);
    };
    // Without the `sys`, `builtins`, and `pickle` modules, only built-in
    // data is decoded natively.
    let instances = LoadsInstances::new(modules);
    let general_next = std::sync::atomic::AtomicU8::new(0);
    // Weak guards cannot create a hidden Rust-closure cycle through the
    // unpickler's Python functions and their module globals.
    Ok(Object::Builtin(Rc::new(BuiltinFn {
        name: "try_loads",
        binds_instance: false,
        call: Box::new(move |args| {
            // (A seventh argument, `True`: the memo comes back too, for an
            // unpickler object. Or the list that is its memo so far, which
            // the load's own values are added to.)
            let (args, keep_memo, base) = match args {
                [args @ .., Object::Bool(keep)] if args.len() == 6 => (args, *keep, None),
                [args @ .., Object::List(base)] if args.len() == 6 => (args, true, Some(base)),
                args => (args, false, None),
            };
            let [data, Object::Type(class), Object::Bool(fix_imports), Object::Str(encoding), Object::Str(errors), Object::None] =
                args
            else {
                return Ok(Object::None);
            };
            if encoding.as_ref() != "ASCII"
                || errors.as_ref() != "strict"
                || !guard.matches_class(class)
            {
                return Ok(Object::None);
            }
            data.check_simple_buffer()?;
            // (Made once: no code runs between the attempts that ask.)
            let made = std::cell::OnceCell::new();
            let context = || made.get_or_init(|| instances.as_ref()?.context()).clone();
            // Streams like the last one, which the first decoder declined,
            // go to the general one at once, a few at a time.
            if ahead(&general_next) {
                if let Some(loaded) = load_generally(data, &guard, &context, *fix_imports, base) {
                    return Ok(loaded_result(loaded?, keep_memo, base));
                }
            }
            // A one-element tuple distinguishes a decoded None from a
            // request to use the existing unpickler.
            let decoded = match data {
                Object::Bytes(data) => decode_for(
                    data,
                    |opcodes| guard.holds(opcodes),
                    &context,
                    keep_memo,
                    *fix_imports,
                    base.cloned(),
                ),
                // Decoding runs no Python code, so the borrow is safe.
                Object::ByteArray(data) => decode_for(
                    &data.borrow(),
                    |opcodes| guard.holds(opcodes),
                    &context,
                    keep_memo,
                    *fix_imports,
                    base.cloned(),
                ),
                // (What `multiprocessing` hands over.)
                Object::MemoryView(view) if plain_view(view) => view.with_bytes(|data| {
                    decode_for(
                        data,
                        |opcodes| guard.holds(opcodes),
                        &context,
                        keep_memo,
                        *fix_imports,
                        base.cloned(),
                    )
                }),
                _ => None,
            };
            if decoded.is_none() {
                if let Some(loaded) = load_generally(data, &guard, &context, *fix_imports, base) {
                    general_next.store(AHEAD, std::sync::atomic::Ordering::Relaxed);
                    return Ok(loaded_result(loaded?, keep_memo, base));
                }
            }
            Ok(match decoded {
                None => Object::None,
                Some(loaded) => loaded_result(loaded, keep_memo, base),
            })
        }),
        call_kw: None,
    })))
}

struct ClassFunctionsGuard {
    class: Weak<TypeObject>,
    version: u64,
    functions: Vec<FunctionGuard>,
}

impl ClassFunctionsGuard {
    fn new(class: &Rc<TypeObject>) -> Option<Self> {
        let functions = class
            .dict
            .borrow()
            .iter()
            .filter(|(_, value)| matches!(value, Object::Function(_)))
            .map(|(_, value)| FunctionGuard::new(value))
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            class: Rc::downgrade(class),
            version: class.attr_version.get(),
            functions,
        })
    }

    /// The class is unchanged; with `proven` (see [`proven_edits`]) its
    /// functions' code and defaults are taken as unchanged too.
    fn holds_with(&self, proven: bool) -> bool {
        // An unchanged version proves the class holds the same functions;
        // each one's code and defaults can still change in place.
        self.class.strong_count() > 0
            // SAFETY: a live strong count keeps the class allocated.
            && unsafe { &*self.class.as_ptr() }.attr_version.peek() == self.version
            && (proven || self.functions.iter().all(FunctionGuard::holds_live))
    }
}

struct DumpDescriptorGuard {
    instance: Weak<crate::types::PyInstance>,
    class: ClassFunctionsGuard,
    function: FunctionGuard,
}

impl DumpDescriptorGuard {
    fn new(value: &Object) -> Option<Self> {
        let Object::Instance(instance) = value else {
            return None;
        };
        Some(Self {
            instance: Rc::downgrade(instance),
            class: ClassFunctionsGuard::new(&instance.class.borrow())?,
            function: FunctionGuard::new(&instance.slot_get("_func")?)?,
        })
    }

    fn holds(&self, value: &Object, proven: bool) -> bool {
        let Object::Instance(instance) = value else {
            return false;
        };
        Rc::as_ptr(instance) == self.instance.as_ptr()
            && Rc::as_ptr(&instance.class.borrow()) == self.class.class.as_ptr()
            && self.class.holds_with(proven)
            && instance.slot_get("_func").is_some_and(|f| {
                if proven {
                    self.function.is_same(&f)
                } else {
                    self.function.holds(&f)
                }
            })
    }
}

struct PicklerGuard {
    class: Weak<TypeObject>,
    hierarchy: Vec<ClassFunctionsGuard>,
    dump: DumpDescriptorGuard,
    dispatch: Weak<RefCell<DictData>>,
    entries: Vec<(Weak<TypeObject>, FunctionGuard)>,
    /// The function-edit count at which every guarded function last held.
    proven: std::sync::atomic::AtomicU64,
    /// The dispatch table's mutation stamp when its entries last matched.
    dispatch_stamp: std::sync::atomic::AtomicU64,
}

impl PicklerGuard {
    fn new(class: &Rc<TypeObject>) -> Option<Self> {
        let Object::Dict(dispatch) = class.lookup("dispatch")? else {
            return None;
        };
        let entries = dispatch
            .borrow()
            .iter()
            .map(|(key, value)| {
                let Object::Type(key) = &key.0 else {
                    return None;
                };
                Some((Rc::downgrade(key), FunctionGuard::new(value)?))
            })
            .collect::<Option<Vec<_>>>()?;
        let mut hierarchy = vec![ClassFunctionsGuard::new(class)?];
        for base in class.mro.borrow().iter() {
            if !Rc::ptr_eq(base, class) {
                hierarchy.push(ClassFunctionsGuard::new(base)?);
            }
        }
        Some(Self {
            class: Rc::downgrade(class),
            hierarchy,
            dump: DumpDescriptorGuard::new(&class.lookup("dump")?)?,
            dispatch: Rc::downgrade(&dispatch),
            entries,
            proven: std::sync::atomic::AtomicU64::new(u64::MAX),
            dispatch_stamp: std::sync::atomic::AtomicU64::new(u64::MAX),
        })
    }

    fn holds(&self, class: &Rc<TypeObject>) -> bool {
        let (proven, edits) = proven_edits(&self.proven);
        if Rc::as_ptr(class) != self.class.as_ptr()
            || !self.hierarchy.iter().all(|guard| guard.holds_with(proven))
        {
            return false;
        }
        // (With the whole hierarchy unchanged, `dump` resolves to the
        // guarded descriptor; its `_func` can still be reassigned.)
        let dump = if proven {
            self.dump.instance.upgrade().map(Object::Instance)
        } else {
            class.lookup("dump")
        };
        if !dump.is_some_and(|value| self.dump.holds(&value, proven)) {
            return false;
        }
        let Some(dispatch) = self.dispatch.upgrade() else {
            return false;
        };
        let dispatch = dispatch.borrow();
        let stamp = dispatch.mutation_stamp();
        if proven
            && stamp
                == self
                    .dispatch_stamp
                    .load(std::sync::atomic::Ordering::Relaxed)
        {
            return true;
        }
        let holds = dispatch.len() == self.entries.len()
            && dispatch
                .iter()
                .zip(&self.entries)
                .all(|((key, value), (kind, function))| {
                    matches!(&key.0, Object::Type(current) if Rc::as_ptr(current) == kind.as_ptr())
                        && if proven {
                            function.is_same(value)
                        } else {
                            function.holds(value)
                        }
                });
        if holds {
            self.dispatch_stamp
                .store(stamp, std::sync::atomic::Ordering::Relaxed);
            if !proven {
                self.proven
                    .store(edits, std::sync::atomic::Ordering::Relaxed);
            }
        }
        holds
    }
}

#[allow(clippy::unnecessary_wraps)]
fn make_dumps(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Type(class), modules @ ..] = args else {
        return Ok(Object::None);
    };
    let Some(guard) = PicklerGuard::new(class) else {
        return Ok(Object::None);
    };
    // Without the `sys`, `builtins`, `pickle`, and `copyreg` modules, only
    // built-in data is encoded natively.
    let engine = Rc::new(DumpEngine {
        guard,
        instances: DumpsInstances::new(modules),
        general_next: std::sync::atomic::AtomicU8::new(0),
    });
    Ok(Object::Builtin(Rc::new(BuiltinFn {
        name: "try_dumps",
        binds_instance: false,
        call: Box::new(move |args| {
            // (Two more arguments for a pickler object: whether the memo
            // comes back too, and the pickler's own `dispatch_table`. Or,
            // for one that has dumped before, the list of what it has
            // memoized: then a function for this dump and the ones to come
            // comes back, see [`DumpEngine::more`].)
            match args {
                [args @ .., Object::Bool(export), table] if args.len() == 5 => {
                    let Some(call) = DumpCall::new(args, *export, table) else {
                        return Ok(Object::None);
                    };
                    engine.dump(&call, &mut None)
                }
                [Object::List(objs)] => Ok(DumpEngine::more(&engine, objs)),
                args => match DumpCall::new(args, false, &Object::None) {
                    Some(call) => engine.dump(&call, &mut None),
                    None => Ok(Object::None),
                },
            }
        }),
        call_kw: None,
    })))
}

/// The native encoder with what it was made for: the pickler class it
/// stands in for, and the modules an instance's reduction looks at.
struct DumpEngine {
    guard: PicklerGuard,
    instances: Option<DumpsInstances>,
    general_next: std::sync::atomic::AtomicU8,
}

/// The arguments of `try_dumps`.
struct DumpCall<'a> {
    value: &'a Object,
    class: &'a Rc<TypeObject>,
    protocol: u8,
    fix_imports: bool,
    export: bool,
    table: Option<Rc<RefCell<DictData>>>,
}

impl<'a> DumpCall<'a> {
    fn new(args: &'a [Object], export: bool, table: &Object) -> Option<Self> {
        let table = match table {
            Object::None => None,
            Object::Dict(table) => Some(table.clone()),
            _ => return None,
        };
        let [value, Object::Type(class), protocol, Object::Bool(fix_imports), Object::None] = args
        else {
            return None;
        };
        let protocol = match protocol {
            Object::None => 5,
            Object::Int(value) if *value < 0 => 5,
            Object::Int(value @ 0..=5) => *value as u8,
            _ => return None,
        };
        Some(Self {
            value,
            class,
            protocol,
            fix_imports: *fix_imports,
            export,
            table,
        })
    }
}

/// A pickler object's memo between its dumps (see [`DumpEngine::more`]).
#[derive(Default)]
struct Dumped {
    kept: encode::Kept,
    /// A dump took the general engine: so do the ones after it.
    general: bool,
}

impl DumpEngine {
    /// The pickle `call` asks for (with `export`, and the values it
    /// memoized), or None. `dumped` is a pickler's memo, taken out: it
    /// comes back only from a dump that goes through.
    fn dump(
        &self,
        call: &DumpCall<'_>,
        dumped: &mut Option<Dumped>,
    ) -> Result<Object, RuntimeError> {
        if !self.guard.holds(call.class) {
            return Ok(Object::None);
        }
        let more = dumped.is_some();
        let Dumped {
            mut kept,
            mut general,
        } = dumped.take().unwrap_or_default();
        // (Made once, as for the unpickler.)
        let made = std::cell::OnceCell::new();
        let context = || {
            made.get_or_init(|| self.instances.as_ref()?.context())
                .clone()
        };
        let encoded = if general || (!more && call.protocol >= 4 && ahead(&self.general_next)) {
            dump_generally(call, &context, more.then_some(kept))?
        } else {
            match encode::encode_for(
                call.value,
                call.protocol,
                call.fix_imports,
                &context,
                call.export,
                call.table.clone(),
                more.then(|| std::mem::take(&mut kept)),
            ) {
                None if call.protocol >= 4 => {
                    if more {
                        return Ok(Object::Bool(false));
                    }
                    self.general_next
                        .store(AHEAD, std::sync::atomic::Ordering::Relaxed);
                    general = true;
                    dump_generally(call, &context, None)?
                }
                encoded => encoded,
            }
        };
        Ok(match encoded {
            None => Object::None,
            Some((data, memo, kept)) if call.export => {
                *dumped = kept.map(|kept| Dumped { kept, general });
                let memo = Object::new_list(memo);
                crate::gc_trace::track(&memo);
                Object::new_tuple_array([Object::Bytes(SharedSlice::from(data)), memo])
            }
            Some((data, ..)) => Object::Bytes(SharedSlice::from(data)),
        })
    }

    /// `more(obj, cls, protocol, fix_imports, None, dispatch_table)`: the
    /// further dumps of a pickler that has memoized `objs`: the bytes of the
    /// one asked for, `objs` extended with what it memoized; None where the
    /// Python pickler must run. The function keeps the pickler's memo, by
    /// identity, over the objects that `objs` holds (weakly, so that no
    /// cycle through the pickler hides from the collector).
    fn more(engine: &Rc<Self>, objs: &Rc<RefCell<Vec<Object>>>) -> Object {
        let (engine, objs) = (engine.clone(), Rc::downgrade(objs));
        let state: RefCell<Option<Dumped>> = RefCell::new(None);
        Object::Builtin(Rc::new(BuiltinFn {
            name: "more",
            binds_instance: false,
            call: Box::new(move |args| {
                let ([args @ .., table], Some(objs)) = (args, objs.upgrade()) else {
                    return Ok(Object::None);
                };
                let Some(call) = DumpCall::new(args, true, table) else {
                    return Ok(Object::None);
                };
                let mut dumped = state.try_borrow_mut().ok().and_then(|mut s| s.take());
                let mut general = false;
                loop {
                    let fits = |d: &Dumped| d.kept.is_of(&objs.borrow());
                    if !dumped.as_ref().is_some_and(fits) {
                        let Some(kept) = encode::Kept::over(&objs.borrow()) else {
                            return Ok(Object::None);
                        };
                        dumped = Some(Dumped { kept, general });
                    }
                    match engine.dump(&call, &mut dumped)? {
                        // (Turned down with the memo spent: made again, for
                        // the general engine.)
                        Object::Bool(false) if !general => general = true,
                        Object::Tuple(made) => {
                            if let Object::List(new) = &made[1] {
                                objs.borrow_mut().append(&mut new.borrow_mut());
                            }
                            if let Ok(mut state) = state.try_borrow_mut() {
                                *state = dumped;
                            }
                            return Ok(made[0].clone());
                        }
                        _ => return Ok(Object::None),
                    }
                }
            }),
            call_kw: None,
        }))
    }
}

/// How many calls go straight to the general engine after one that had to.
const AHEAD: u8 = 15;

/// Whether this call is one of those, which it uses up.
#[inline]
fn ahead(next: &std::sync::atomic::AtomicU8) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let left = next.load(Relaxed);
    if left != 0 {
        next.store(left - 1, Relaxed);
    }
    left != 0
}

/// What `try_loads` returns for a decoded value: it alone, or with the memo
/// (`base`, an unpickler's so far, and the load's own after it).
fn loaded_result(
    (value, mut memo): (Object, Vec<Object>),
    keep_memo: bool,
    base: Option<&Rc<RefCell<Vec<Object>>>>,
) -> Object {
    if !keep_memo {
        return Object::new_tuple_array([value]);
    }
    if let Some(base) = base {
        base.borrow_mut().append(&mut memo);
        return Object::new_tuple_array([value, Object::List(base.clone())]);
    }
    let memo = Object::new_list(memo);
    crate::gc_trace::track(&memo);
    Object::new_tuple_array([value, memo])
}

/// The pickle of what the encoder declines (and with `export` the values
/// memoized), by the pickler that calls the interpreter; `None` where that
/// too leaves it to the Python one, before any code has run.
#[cold]
#[inline(never)]
fn dump_generally(
    call: &DumpCall<'_>,
    context: &dyn Fn() -> Option<encode::InstanceContext>,
    prior: Option<encode::Kept>,
) -> Result<Option<encode::Encoded>, RuntimeError> {
    let (Some(interp), Some(resolved)) =
        (crate::vm_singletons::current_interpreter_ptr(), context())
    else {
        return Ok(None);
    };
    // SAFETY: published by the enclosing VM frame on this thread.
    let interp = unsafe { &mut *interp };
    encode::general::encode_general(
        interp,
        call.value,
        call.protocol,
        call.fix_imports,
        resolved,
        call.export,
        call.table.clone(),
        prior,
    )
    .map(Some)
}

/// Whether `view`'s bytes can be read as they lie (any other view is the
/// unpickler's to refuse).
fn plain_view(view: &crate::object::PyMemoryView) -> bool {
    !view.released.get() && view.is_c_contiguous()
}

/// What the stream `data` holds, and the memo's values, by the unpickler
/// that calls the interpreter; `None` where that too leaves it to the
/// Python one, before any code has run.
#[cold]
#[inline(never)]
fn load_generally(
    data: &Object,
    guard: &UnpicklerGuard,
    context: &dyn Fn() -> Option<DecodeContext>,
    fix_imports: bool,
    base: Option<&Rc<RefCell<Vec<Object>>>>,
) -> Option<Result<(Object, Vec<Object>), RuntimeError>> {
    let interp = crate::vm_singletons::current_interpreter_ptr()?;
    // SAFETY: published by the enclosing VM frame on this thread.
    let interp = unsafe { &mut *interp };
    let validate = |opcodes: &Opcodes| guard.holds(opcodes);
    match data {
        // (`data` keeps the bytes, which don't change.)
        Object::Bytes(bytes) => {
            decode_general::decode_general(interp, bytes, fix_imports, validate, context, base)
        }
        // (The code that runs may change a bytearray: a copy.)
        Object::ByteArray(bytes) => {
            let copy = bytes.borrow().to_vec();
            decode_general::decode_general(interp, &copy, fix_imports, validate, context, base)
        }
        Object::MemoryView(view) if plain_view(view) => {
            let copy = view.to_bytes();
            decode_general::decode_general(interp, &copy, fix_imports, validate, context, base)
        }
        _ => None,
    }
}

const STACK_GLOBAL: u8 = 0x93;
const GLOBAL: u8 = b'c';
const NEWOBJ: u8 = 0x81;
const BUILD: u8 = b'b';
/// The deepest container nesting that is decoded natively.
const MAX_DEPTH: u32 = 128;

/// `sys.modules`, produced on demand once a stream names a class.
#[derive(Clone)]
struct DecodeContext {
    modules: Rc<RefCell<DictData>>,
    /// `_compat_pickle`'s `NAME_MAPPING` and `IMPORT_MAPPING`, by which a
    /// stream below protocol 3 renames a Python 2 class under
    /// `fix_imports`.
    forward: Option<[Rc<RefCell<DictData>>; 2]>,
    /// Whether `copyreg._reconstructor` and `_codecs.encode` are the
    /// functions the engine stands in for.
    reduce: bool,
}

/// Push `$value` (with node number `$node`, by default [`LEAF`]) onto the
/// decoder stack, written straight into its slot. A value built in a
/// temporary (with a byte store for its variant) and then copied with word
/// loads stalls store forwarding, and the decoder's opcode arms otherwise
/// share such a temporary.
macro_rules! push_entry {
    ($stack:expr, $value:expr) => {
        push_entry!($stack, $value, LEAF)
    };
    ($stack:expr, $value:expr, $node:expr) => {
        push_in_place!($stack, ($value, $node))
    };
}

/// Push `$value` onto the vector `$items`, written straight into its slot
/// (see [`push_entry`]).
macro_rules! push_in_place {
    ($items:expr, $value:expr) => {{
        let items = &mut *$items;
        if items.len() == items.capacity() {
            items.try_reserve(1).ok()?;
        }
        items.spare_capacity_mut().first_mut()?.write($value);
        // SAFETY: the slot past the end has just been initialized.
        unsafe { items.set_len(items.len() + 1) };
    }};
}

#[inline(always)]
fn push<T>(items: &mut Vec<T>, value: T) -> Option<()> {
    // (The fallible reservation only when the vector is full.)
    if items.len() == items.capacity() {
        items.try_reserve(1).ok()?;
    }
    items.push(value);
    Some(())
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    /// The end of the current frame, or of the data outside a frame.
    limit: usize,
    framed: bool,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8], pos: usize) -> Self {
        Self {
            data,
            pos,
            limit: data.len(),
            framed: false,
        }
    }

    #[inline(always)]
    fn read(&mut self, size: usize) -> Option<&'a [u8]> {
        if size <= self.limit - self.pos {
            let value = self.data.get(self.pos..self.pos + size)?;
            self.pos += size;
            return Some(value);
        }
        self.read_past_limit(size)
    }

    /// A read beyond the current limit, which leaves a frame that ends
    /// where the read begins, and fails otherwise.
    #[cold]
    fn read_past_limit(&mut self, size: usize) -> Option<&'a [u8]> {
        if !self.framed || self.pos != self.limit {
            return None;
        }
        self.framed = false;
        self.limit = self.data.len();
        let end = self.pos.checked_add(size)?;
        let value = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(value)
    }

    /// Whether the current frame (or the data outside one) continues with
    /// `bytes`, compared byte by byte (not with a call to `memcmp`).
    #[inline(always)]
    fn next_is<const N: usize>(&self, bytes: [u8; N]) -> bool {
        self.limit - self.pos >= N
            && bytes
                .iter()
                .enumerate()
                .all(|(i, byte)| self.data.get(self.pos + i) == Some(byte))
    }

    #[inline(always)]
    fn byte(&mut self) -> Option<u8> {
        if self.pos < self.limit {
            let value = *self.data.get(self.pos)?;
            self.pos += 1;
            return Some(value);
        }
        Some(self.read_past_limit(1)?[0])
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.read(4)?.try_into().ok()?))
    }

    /// Whether the stream continues with the BINPUT of memo slot `slot`.
    #[inline(always)]
    fn next_put(&self, slot: usize) -> bool {
        self.limit - self.pos >= 2
            && self.data.get(self.pos) == Some(&b'q')
            && self.data.get(self.pos + 1).copied().map(usize::from) == Some(slot)
    }

    /// A text instruction's argument: the bytes up to the next newline,
    /// which the read passes.
    fn line(&mut self) -> Option<&'a [u8]> {
        let rest = self.data.get(self.pos..self.limit)?;
        let end = rest.iter().position(|&byte| byte == b'\n')?;
        self.pos += end + 1;
        rest.get(..end)
    }

    /// A text instruction's memo slot: plain decimal digits.
    fn slot_line(&mut self) -> Option<usize> {
        let line = self.line()?;
        if line.is_empty() || line.len() > 9 || !line.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(line).ok()?.parse().ok()
    }

    fn size64(&mut self) -> Option<usize> {
        usize::try_from(u64::from_le_bytes(self.read(8)?.try_into().ok()?)).ok()
    }

    fn frame(&mut self) -> Option<()> {
        // FRAME is valid only after the preceding frame has ended. In
        // particular, its argument cannot be read out of an active frame.
        if self.framed {
            return None;
        }
        let size = self.size64()?;
        let end = self.pos.checked_add(size)?;
        if end > self.data.len() {
            return None;
        }
        self.framed = true;
        self.limit = end;
        Some(())
    }
}

fn pop<V>(stack: &mut Vec<V>, marks: &[usize]) -> Option<V> {
    let begin = stack.len().checked_sub(1)?;
    if marks.last().is_some_and(|mark| begin < *mark) {
        return None;
    }
    stack.pop()
}

fn top<'a, V>(stack: &'a [V], marks: &[usize]) -> Option<&'a V> {
    if marks.last() == Some(&stack.len()) {
        return None;
    }
    stack.last()
}

/// Whether the items from `begin` on and the container below them all lie
/// above the innermost mark.
fn is_batch<V>(stack: &[V], begin: usize, marks: &[usize]) -> bool {
    begin != 0 && begin <= stack.len() && marks.last().is_none_or(|mark| begin > *mark)
}

/// A value on the stack or in the memo, with the number of the [`Node`]
/// that describes it, [`LEAF`], or [`CLASS`].
type Entry = (Object, NodeId);

/// A node number. It is word-sized, like the rest of an [`Entry`], so an
/// entry is copied with the same word stores that wrote it.
type NodeId = u64;

/// `value.clone()`, in line for the kinds that streams memoize, as a copy
/// of the existing value's words: a value rebuilt in a temporary would be
/// copied with word loads that stall on the byte store of its variant.
#[inline(always)]
fn clone_value(value: &Object) -> Object {
    match value {
        Object::Str(text) => std::mem::forget(text.clone()),
        Object::Tuple(items) => std::mem::forget(items.clone()),
        Object::List(items) => std::mem::forget(items.clone()),
        Object::Dict(items) => std::mem::forget(items.clone()),
        Object::Instance(instance) => std::mem::forget(instance.clone()),
        Object::Type(class) => std::mem::forget(class.clone()),
        Object::None | Object::Bool(_) | Object::Int(_) | Object::Float(_) => {}
        _ => return value.clone(),
    }
    // SAFETY: each kind above is a plain value or a single counted
    // reference, whose clone is a copy of the same words holding one more
    // reference: the one just taken and forgotten, which the copy owns.
    unsafe { std::ptr::read(value) }
}

/// The dictionary (or None) and the slot dictionary of a BUILD state pair.
#[allow(clippy::type_complexity)]
fn state_dicts<'s>(
    first: &'s Object,
    second: &'s Object,
) -> Option<(Option<&'s Rc<RefCell<DictData>>>, &'s Rc<RefCell<DictData>>)> {
    let Object::Dict(slots) = second else {
        return None;
    };
    match first {
        Object::None => Some((None, slots)),
        Object::Dict(dict) => Some((Some(dict), slots)),
        _ => None,
    }
}

/// The node number of a value that isn't a container.
const LEAF: NodeId = 0;
/// The node number of a class, which only NEWOBJ may consume.
const CLASS: NodeId = NodeId::MAX;
/// The node number of a memo slot whose container's storage moved into an
/// instance. Reading it returns to the full unpickler.
const SPENT: NodeId = NodeId::MAX - 1;
/// The node number of a function REDUCE may call, its value an `int` that
/// says which: [`ENCODE`] or [`RECONSTRUCTOR`].
const CALLABLE: NodeId = NodeId::MAX - 2;
/// The node number of a built-in type a stream names: `object`, as
/// `_reconstructor`'s base, or `bytes`, called for an empty one.
const BASE: NodeId = NodeId::MAX - 3;
/// The node number of `_reconstructor`'s arguments `(cls, object, None)`,
/// its value the class.
const RECON: NodeId = NodeId::MAX - 4;
/// The first node number that stands for something other than a value the
/// result may hold.
const FIRST_MARK: NodeId = RECON;
/// `_codecs.encode`, as a [`CALLABLE`]'s value.
const ENCODE: i64 = 1;
/// `copyreg._reconstructor`, as a [`CALLABLE`]'s value.
const RECONSTRUCTOR: i64 = 2;
/// [`Node::memo`] for a container that no memo slot holds.
const UNMEMOIZED: u32 = u32::MAX;
/// [`Node::memo`] for a container that more than one memo slot holds.
const MEMOIZED_TWICE: u32 = u32::MAX - 1;

/// What the decoder knows about one container or instance it built.
struct Node {
    /// One more than the height of the tallest container inside it.
    height: u32,
    /// Whether a container, tuple, or BUILD has taken it. Only a container
    /// that nothing holds yet may receive items, so an item can never reach
    /// its own container (a cycle), and no height ever has to propagate
    /// to an enclosing container.
    held: bool,
    /// The memo slot that holds it, or one of the markers above.
    memo: u32,
    /// For a two-item tuple, the node numbers of its items.
    pair: [NodeId; 2],
}

/// A class that NEWOBJ and BUILD can handle without calling Python code.
struct PlainClass {
    class: Rc<TypeObject>,
    has_dict: bool,
}

impl PlainClass {
    fn resolve(context: &DecodeContext, module: &str, name: &str) -> Option<Self> {
        Self::of(classes::resolve_global(&context.modules, module, name)?)
    }

    fn of(class: Rc<TypeObject>) -> Option<Self> {
        let has_dict = classes::plain_layout(&class, classes::DECODE_HOOKS)?;
        if !classes::benign_metaclass(&class) {
            return None;
        }
        // `object.__new__` refuses a class with abstract methods.
        match class.lookup("__abstractmethods__") {
            None => {}
            Some(Object::FrozenSet(names)) if names.is_empty() => {}
            Some(_) => return None,
        }
        Some(Self { class, has_dict })
    }
}

struct Opcodes([bool; 256]);

impl Opcodes {
    fn insert(&mut self, opcode: u8) {
        // One indexed store avoids a shift and a read-modify-write on each
        // decoded instruction. This scratch is local to one decode.
        self.0[usize::from(opcode)] = true;
    }

    fn contains(&self, opcode: u8) -> bool {
        self.0[usize::from(opcode)]
    }
}

/// Builds the result in one pass over the stream. The objects stay private
/// until the whole stream has been accepted: any reason to return to the
/// full unpickler drops them, and dropping them runs no Python code (an
/// instance's class is proven to have no finalizer).
struct Decoder<'c> {
    opcodes: Opcodes,
    nodes: Vec<Node>,
    memo: Vec<Entry>,
    /// Every class that STACK_GLOBAL resolved.
    classes: Vec<PlainClass>,
    context: &'c dyn Fn() -> Option<DecodeContext>,
    resolved: Option<DecodeContext>,
    /// The `__slots__` members already verified in this stream (see
    /// `classes::is_member_slot`): every instance of a class names the
    /// same ones.
    member_slots: Vec<(*const TypeObject, SharedStr)>,
    /// State keys and their interned strings (see [`Self::intern`]).
    interned: Vec<(SharedStr, SharedStr)>,
    /// Emptied state dictionaries that nothing else can reach, with their
    /// tables' capacity, for the next EMPTY_DICT.
    spare_dicts: Vec<Rc<RefCell<DictData>>>,
    /// Every list and dictionary, and every instance tracked from birth, in
    /// creation order. Those the result can reach join the cycle collector
    /// once the stream is accepted.
    containers: Vec<Object>,
    /// The caller takes the memo with the result (an unpickler object, whose
    /// memo later loads read): every slot keeps its value, so no state
    /// gives its storage away.
    keep_memo: bool,
    /// The stream's protocol: its PROTO header's, or 0 without one.
    proto: u8,
    /// `fix_imports`, which renames a class a stream below protocol 3
    /// names.
    fix_imports: bool,
    /// The memo an unpickler object's earlier loads left, whose slots come
    /// before [`Self::memo`]'s, and how many it has.
    base: Option<Rc<RefCell<Vec<Object>>>>,
    base_len: usize,
}

/// INT's or LONG's argument as the pickler writes it: plain decimal digits
/// with an optional minus sign. (`int(text, 0)` reads more spellings, which
/// stay with the full unpickler, as does a number past the default limit
/// on digits.)
fn decimal(line: &[u8]) -> Option<Object> {
    let digits = line.strip_prefix(b"-").unwrap_or(line);
    if digits.is_empty()
        || digits.len() > 4300
        || !digits.iter().all(u8::is_ascii_digit)
        || (digits.len() > 1 && digits[0] == b'0')
    {
        return None;
    }
    let text = std::str::from_utf8(line).ok()?;
    if let Ok(value) = text.parse::<i64>() {
        return Some(Object::Int(value));
    }
    Some(Object::int_from_bigint(text.parse::<BigInt>().ok()?))
}

/// FLOAT's argument as the pickler writes it (`repr` of a float).
fn float_line(line: &[u8]) -> Option<f64> {
    match line {
        b"inf" => return Some(f64::INFINITY),
        b"-inf" => return Some(f64::NEG_INFINITY),
        b"nan" => return Some(f64::NAN),
        _ => {}
    }
    let plain =
        |byte: &u8| byte.is_ascii_digit() || matches!(byte, b'+' | b'-' | b'.' | b'e' | b'E');
    if line.is_empty() || !line.iter().all(plain) {
        return None;
    }
    std::str::from_utf8(line).ok()?.parse().ok()
}

/// UNICODE's argument, in the `raw-unicode-escape` form the pickler
/// writes: Latin-1 bytes, and `\uXXXX` or `\UXXXXXXXX` for everything else
/// (a backslash and a newline included). Another use of a backslash, or a
/// surrogate, stays with the full unpickler.
fn raw_unicode(line: &[u8]) -> Option<String> {
    let mut out = String::new();
    out.try_reserve(line.len()).ok()?;
    let mut rest = line;
    while let Some((&byte, tail)) = rest.split_first() {
        if byte != b'\\' {
            out.push(char::from(byte));
            rest = tail;
            continue;
        }
        let (kind, tail) = tail.split_first()?;
        let width = match kind {
            b'u' => 4,
            b'U' => 8,
            _ => return None,
        };
        let hex = tail.get(..width)?;
        if !hex.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        let code = u32::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?;
        out.push(char::from_u32(code)?);
        rest = tail.get(width..)?;
    }
    Some(out)
}

/// `module` and `name` as `fix_imports` renames them for a stream below
/// protocol 3 (see `_compat_pickle`), or `Some(None)` for a pair it leaves
/// alone; `None` when the mappings can't be read without running code.
fn forward(context: &DecodeContext, module: &str, name: &str) -> Option<Option<(String, String)>> {
    fn pair(value: &Object) -> Option<(&SharedStr, &SharedStr)> {
        let Object::Tuple(pair) = value else {
            return None;
        };
        let mut pair = pair.iter();
        match (pair.next(), pair.next(), pair.next()) {
            (Some(Object::Str(m)), Some(Object::Str(n)), None) => Some((m, n)),
            _ => None,
        }
    }
    let [names, imports] = context.forward.as_ref()?;
    for (key, value) in names.borrow().iter() {
        let (m, n) = pair(&key.0)?;
        if m.as_ref() == module && n.as_ref() == name {
            let (m, n) = pair(value)?;
            return Some(Some((m.to_string(), n.to_string())));
        }
    }
    match classes::pure_get(&imports.borrow(), module)? {
        Some(Object::Str(mapped)) => Some(Some((mapped.to_string(), name.to_owned()))),
        Some(_) => None,
        None => Some(None),
    }
}

/// A decoder's vectors, kept empty between calls with their capacity, so a
/// `loads` loop neither reallocates nor regrows them.
#[derive(Default)]
struct Scratch {
    stack: Vec<Entry>,
    marks: Vec<usize>,
    memo: Vec<Entry>,
    nodes: Vec<Node>,
    containers: Vec<Object>,
}

impl Scratch {
    /// The largest vector kept between calls.
    const MAX_KEPT: usize = 1 << 14;

    fn take() -> Self {
        SPARE_SCRATCH
            .with(std::cell::Cell::take)
            .unwrap_or_default()
    }

    /// Empty the vectors (releasing what they hold, which runs no Python
    /// code) and keep them for the next call.
    fn keep(mut self) {
        self.stack.clear();
        self.marks.clear();
        self.memo.clear();
        self.nodes.clear();
        self.containers.clear();
        if self.stack.capacity().max(self.marks.capacity()) <= Self::MAX_KEPT
            && self.memo.capacity().max(self.nodes.capacity()) <= Self::MAX_KEPT
            && self.containers.capacity() <= Self::MAX_KEPT
        {
            SPARE_SCRATCH.with(|spare| spare.set(Some(self)));
        }
    }
}

thread_local! {
    static SPARE_SCRATCH: std::cell::Cell<Option<Scratch>> = const { std::cell::Cell::new(None) };
}

impl<'c> Decoder<'c> {
    fn new(
        context: &'c dyn Fn() -> Option<DecodeContext>,
        scratch: &mut Scratch,
        keep_memo: bool,
        proto: u8,
        fix_imports: bool,
        base: Option<Rc<RefCell<Vec<Object>>>>,
    ) -> Self {
        Self {
            keep_memo,
            base_len: base.as_ref().map_or(0, |base| base.borrow().len()),
            base,
            proto,
            fix_imports,
            opcodes: Opcodes([false; 256]),
            nodes: std::mem::take(&mut scratch.nodes),
            memo: std::mem::take(&mut scratch.memo),
            classes: Vec::new(),
            context,
            resolved: None,
            member_slots: Vec::new(),
            interned: Vec::new(),
            spare_dicts: Vec::new(),
            containers: std::mem::take(&mut scratch.containers),
        }
    }

    /// Return the vectors to `scratch`.
    fn recycle(self, scratch: &mut Scratch) {
        scratch.nodes = self.nodes;
        scratch.memo = self.memo;
        scratch.containers = self.containers;
    }

    #[inline(always)]
    fn opcode(&mut self, value: u8) {
        self.opcodes.insert(value);
    }

    fn node(&mut self, height: u32, pair: [NodeId; 2]) -> Option<NodeId> {
        if height > MAX_DEPTH {
            return None;
        }
        let number = NodeId::try_from(self.nodes.len())
            .ok()?
            .checked_add(1)
            .filter(|&number| number < FIRST_MARK)?;
        push(
            &mut self.nodes,
            Node {
                height,
                held: false,
                memo: UNMEMOIZED,
                pair,
            },
        )?;
        Some(number)
    }

    /// Push a new, empty dictionary, reusing a moved state's when one waits.
    #[inline(always)]
    fn empty_dict(&mut self, stack: &mut Vec<Entry>) -> Option<()> {
        let node = self.node(1, [LEAF; 2])?;
        let dict = match self.spare_dicts.pop() {
            // (A spare is already in `containers`.)
            Some(dict) => dict,
            None => {
                let dict = Rc::new(RefCell::new(DictData::default()));
                push_in_place!(&mut self.containers, Object::Dict(dict.clone()));
                dict
            }
        };
        push_entry!(stack, Object::Dict(dict), node);
        Some(())
    }

    /// Push a new, empty list.
    #[inline(always)]
    fn empty_list(&mut self, stack: &mut Vec<Entry>) -> Option<()> {
        let node = self.node(1, [LEAF; 2])?;
        let list = Rc::new(RefCell::new(Vec::new()));
        push_in_place!(&mut self.containers, Object::List(list.clone()));
        push_entry!(stack, Object::List(list), node);
        Some(())
    }

    /// Mark the value of node `node` as taken by a container, and return its
    /// height. A class can't be taken.
    #[inline]
    fn hold(&mut self, node: NodeId) -> Option<u32> {
        if node == LEAF {
            return Some(0);
        }
        // (CLASS lies beyond every node.)
        let node = self.nodes.get_mut(usize::try_from(node - 1).ok()?)?;
        node.held = true;
        Some(node.height)
    }

    /// Let the container of node `node`, which nothing may hold yet, take
    /// items no taller than `height`.
    fn grow(&mut self, node: NodeId, height: u32) -> Option<()> {
        let node = self
            .nodes
            .get_mut(usize::try_from(node.checked_sub(1)?).ok()?)?;
        if node.held {
            return None;
        }
        node.height = node.height.max(height + 1);
        (node.height <= MAX_DEPTH).then_some(())
    }

    fn memoize(&mut self, entry: &Entry) -> Option<()> {
        let slot = u32::try_from(self.memo.len()).ok()?;
        if let Some(node) = (entry.1.checked_sub(1))
            .and_then(|index| usize::try_from(index).ok())
            .and_then(|index| self.nodes.get_mut(index))
        {
            node.memo = if node.memo == UNMEMOIZED && slot < MEMOIZED_TWICE {
                slot
            } else {
                MEMOIZED_TWICE
            };
        }
        // The value usually was just pushed, its variant with a byte store:
        // each kind is rebuilt from its fields (not copied by words) into
        // the memo's slot.
        let node = entry.1;
        let memo = &mut self.memo;
        match &entry.0 {
            Object::Str(text) => push_entry!(memo, Object::Str(text.clone()), node),
            Object::Tuple(items) => push_entry!(memo, Object::Tuple(items.clone()), node),
            Object::List(items) => push_entry!(memo, Object::List(items.clone()), node),
            Object::Dict(items) => push_entry!(memo, Object::Dict(items.clone()), node),
            Object::Instance(instance) => {
                push_entry!(memo, Object::Instance(instance.clone()), node);
            }
            Object::Type(class) => push_entry!(memo, Object::Type(class.clone()), node),
            other => push_entry!(memo, other.clone(), node),
        }
        Some(())
    }

    /// A MEMOIZE that follows the instruction that pushed the value, taken
    /// without a dispatch: the pickler memoizes nearly every value it
    /// writes.
    #[inline(always)]
    fn memoize_next(&mut self, reader: &mut Reader<'_>, stack: &[Entry]) -> Option<()> {
        if reader.next_is([0x94]) {
            reader.pos += 1;
            self.opcode(0x94);
            self.memoize(stack.last()?)?;
        } else if self.proto < 4 {
            self.memoize_put(reader, stack)?;
        }
        Some(())
    }

    /// [`Self::memoize_next`] for the BINPUT a pickler below protocol 4
    /// writes, out of line: `memoize_next` is part of every instruction
    /// that builds a value.
    #[inline(never)]
    fn memoize_put(&mut self, reader: &mut Reader<'_>, stack: &[Entry]) -> Option<()> {
        if reader.next_put(self.base_len + self.memo.len()) {
            reader.pos += 2;
            self.opcode(b'q');
            self.memoize(stack.last()?)?;
        }
        Some(())
    }

    /// GET: push the value of memo slot `slot`.
    #[inline]
    fn push_memo(&mut self, stack: &mut Vec<Entry>, slot: usize) -> Option<()> {
        let Some(slot) = slot.checked_sub(self.base_len) else {
            return self.push_base(stack, slot);
        };
        let (value, node) = self.memo.get(slot)?;
        if *node == SPENT {
            return None;
        }
        push_entry!(stack, clone_value(value), *node);
        Some(())
    }

    /// [`Self::push_memo`] for a value an earlier load left. It takes no
    /// items here, whatever it is: a [`LEAF`], unless a class to make an
    /// instance of.
    #[inline(never)]
    fn push_base(&mut self, stack: &mut Vec<Entry>, slot: usize) -> Option<()> {
        let value = clone_value(self.base.as_ref()?.borrow().get(slot)?);
        let mut node = LEAF;
        if let Object::Type(class) = &value {
            let known = |c: &PlainClass| Rc::ptr_eq(&c.class, class);
            if self.classes.iter().any(known) {
                node = CLASS;
            } else if let Some(class) = PlainClass::of(class.clone()) {
                push(&mut self.classes, class)?;
                node = CLASS;
            }
        }
        push_entry!(stack, value, node);
        Some(())
    }

    /// The tallest of `items`, after marking them taken.
    fn hold_all(&mut self, items: &[Entry]) -> Option<u32> {
        let mut height = 0;
        for &(_, node) in items {
            height = height.max(self.hold(node)?);
        }
        Some(height)
    }

    /// Replace the items from `begin` on with a tuple of them.
    fn tuple(&mut self, stack: &mut Vec<Entry>, begin: usize) -> Option<()> {
        let height = self.hold_all(&stack[begin..])?;
        let pair = match &stack[begin..] {
            [(_, first), (_, second)] => [*first, *second],
            _ => [LEAF; 2],
        };
        let node = self.node(height + 1, pair)?;
        if begin == stack.len() {
            push_entry!(stack, Object::new_tuple(Vec::new()), node);
        } else {
            let items = crate::tuple_storage::TupleStorage::from_exact_iter(
                stack.drain(begin..).map(|(value, _)| value),
            );
            push_entry!(stack, Object::Tuple(items), node);
        }
        Some(())
    }

    /// APPEND(S): the items from `begin` on join the list below them.
    fn extend(&mut self, stack: &mut Vec<Entry>, begin: usize, marks: &[usize]) -> Option<()> {
        if !is_batch(stack, begin, marks) {
            return None;
        }
        // Taking the items first rejects a list that receives itself.
        let height = self.hold_all(&stack[begin..])?;
        let (Object::List(list), target) = &stack[begin - 1] else {
            return None;
        };
        let list = list.clone();
        self.grow(*target, height)?;
        let mut list = list.borrow_mut();
        list.try_reserve(stack.len() - begin).ok()?;
        list.extend(stack.drain(begin..).map(|(value, _)| value));
        Some(())
    }

    /// SETITEM(S): the pairs from `begin` on join the dictionary below them.
    fn setitems(&mut self, stack: &mut Vec<Entry>, begin: usize, marks: &[usize]) -> Option<()> {
        if !is_batch(stack, begin, marks) || !(stack.len() - begin).is_multiple_of(2) {
            return None;
        }
        let mut height = 0;
        for pair in stack[begin..].as_chunks::<2>().0 {
            // Tuple and float keys retain the full unpickler, including
            // arbitrary nesting and NaN key-identity behavior. So do
            // instances, whose hashing can call Python code.
            if pair[0].1 != LEAF
                || !matches!(
                    pair[0].0,
                    Object::Str(_)
                        | Object::None
                        | Object::Bool(_)
                        | Object::Int(_)
                        | Object::Long(_)
                        | Object::Bytes(_)
                )
            {
                return None;
            }
            height = height.max(self.hold(pair[1].1)?);
        }
        let (Object::Dict(dict), target) = &stack[begin - 1] else {
            return None;
        };
        let dict = dict.clone();
        self.grow(*target, height)?;
        let mut dict = dict.borrow_mut();
        let map: &mut DictMap = &mut dict;
        map.try_reserve((stack.len() - begin) / 2).ok()?;
        let mut items = stack.drain(begin..);
        while let Some((key, _)) = items.next() {
            let (value, _) = items.next()?;
            let Object::Str(name) = key else {
                map.insert(DictKey(key), value);
                continue;
            };
            // `insert` for a string key, which equals only another string:
            // the cached hash and a direct comparison, in line.
            let hash = SharedStr::hash_cached(&name);
            match map.find_by_hash(hash, |key| {
                matches!(&key.0, Object::Str(other) if SharedStr::ptr_eq(other, &name) || *other == name)
            }) {
                Some(i) => {
                    *map.get_index_mut(i).expect("found above").1 = value;
                }
                None => {
                    map.insert_unique_hashed(hash, DictKey(Object::Str(name)), value);
                }
            }
        }
        Some(())
    }

    fn global(&mut self, module: &Object, name: &Object) -> Option<Entry> {
        let (Object::Str(module), Object::Str(name)) = (module, name) else {
            return None;
        };
        self.global_named(module, name)
    }

    /// `find_class(module, name)` for a class [`PlainClass`] accepts, or
    /// (below protocol 4) one of the functions and built-in types that
    /// REDUCE takes here.
    fn global_named(&mut self, module: &str, name: &str) -> Option<Entry> {
        if self.resolved.is_none() {
            self.resolved = Some((self.context)()?);
        }
        let context = self.resolved.as_ref()?;
        let renamed = if self.proto < 3 && self.fix_imports {
            forward(context, module, name)?
        } else {
            None
        };
        let (module, name) = match &renamed {
            Some((module, name)) => (module.as_str(), name.as_str()),
            None => (module, name),
        };
        if self.proto < 4 {
            // Below protocol 4 `name` is one attribute of the module, dots
            // and all.
            if name.contains('.') {
                return None;
            }
            let types = crate::builtin_types::builtin_types();
            let special = match (module, name) {
                // (The memo an unpickler object keeps would have to hold
                // the function itself.)
                ("_codecs", "encode") if context.reduce && !self.keep_memo => {
                    Some((Object::Int(ENCODE), CALLABLE))
                }
                ("copyreg", "_reconstructor") if context.reduce && !self.keep_memo => {
                    Some((Object::Int(RECONSTRUCTOR), CALLABLE))
                }
                ("builtins", "object") => Some((Object::Type(types.object_.clone()), BASE)),
                ("builtins", "bytes") => Some((Object::Type(types.bytes_.clone()), BASE)),
                _ => None,
            };
            if let Some(entry) = special {
                // The name must still be the built-in's own.
                if let (Object::Type(kind), BASE) = &entry {
                    let found = classes::pure_get(&context.modules.borrow(), "builtins")??;
                    let Object::Module(builtins) = found else {
                        return None;
                    };
                    let held = classes::pure_get(&builtins.dict.borrow(), name)??;
                    if !matches!(&held, Object::Type(held) if Rc::ptr_eq(held, kind)) {
                        return None;
                    }
                }
                return Some(entry);
            }
        }
        // An absent module keeps the full unpickler, which imports it.
        let class = PlainClass::resolve(context, module, name)?;
        let value = Object::Type(class.class.clone());
        push(&mut self.classes, class)?;
        Some((value, CLASS))
    }

    /// `_reconstructor`'s arguments `(cls, object, None)` from `begin` on,
    /// replaced by one [`RECON`] entry: whether they were that.
    fn recon_args(stack: &mut Vec<Entry>, begin: usize) -> bool {
        let types = crate::builtin_types::builtin_types();
        let [(Object::Type(_), CLASS), (Object::Type(base), BASE), (Object::None, LEAF)] =
            &stack[begin..]
        else {
            return false;
        };
        if !Rc::ptr_eq(base, &types.object_) {
            return false;
        }
        stack.truncate(begin + 1);
        stack[begin].1 = RECON;
        true
    }

    /// REDUCE for the calls a pickler below protocol 3 writes for built-in
    /// data and plain instances: `_codecs.encode(text, "latin1")` and
    /// `bytes()` (a `bytes` object), and `copyreg._reconstructor(cls,
    /// object, None)` (`object.__new__(cls)`).
    fn reduce(&mut self, stack: &mut Vec<Entry>, callable: Entry, args: Entry) -> Option<()> {
        match (callable, args) {
            ((Object::Int(ENCODE), CALLABLE), (Object::Tuple(items), node))
                if node < FIRST_MARK =>
            {
                let mut items = items.iter();
                let (Some(Object::Str(text)), Some(Object::Str(codec)), None) =
                    (items.next(), items.next(), items.next())
                else {
                    return None;
                };
                if codec.as_ref() != "latin1" {
                    return None;
                }
                let mut bytes = Vec::new();
                bytes.try_reserve_exact(text.len()).ok()?;
                for ch in text.chars() {
                    bytes.push(u8::try_from(u32::from(ch)).ok()?);
                }
                push(stack, (Object::new_bytes(&bytes), LEAF))
            }
            ((Object::Type(kind), BASE), (Object::Tuple(items), node))
                if node < FIRST_MARK
                    && items.is_empty()
                    && Rc::ptr_eq(&kind, &crate::builtin_types::builtin_types().bytes_) =>
            {
                push(stack, (Object::new_bytes([]), LEAF))
            }
            ((Object::Int(RECONSTRUCTOR), CALLABLE), (class @ Object::Type(_), RECON)) => {
                self.newobj(stack, (class, CLASS), (Object::new_tuple(Vec::new()), LEAF))
            }
            _ => None,
        }
    }

    fn newobj(&mut self, stack: &mut Vec<Entry>, class: Entry, args: Entry) -> Option<()> {
        let ((Object::Type(class), CLASS), (Object::Tuple(args), _)) = (class, args) else {
            return None;
        };
        // `object.__new__(cls)` accepts no further arguments.
        if !args.is_empty() {
            return None;
        }
        let node = self.node(1, [LEAF; 2])?;
        // `object.__new__(cls)`, including its cycle-collector registration:
        // deferred, as for a plain class's ordinary construction, until the
        // instance could hold a non-atomic value (the state paths below
        // track it then).
        let instance = if class.native_kind.get() == 0
            && !class.flags.is_builtin
            && !class.instances_need_finalize()
        {
            crate::types::PyInstance::new_deferred(class)
        } else {
            let instance = Rc::new(crate::types::PyInstance::new(class));
            push_in_place!(&mut self.containers, Object::Instance(instance.clone()));
            instance
        };
        push_entry!(stack, Object::Instance(instance), node);
        Some(())
    }

    /// [`classes::is_member_slot`], remembered for this stream. (No Python
    /// runs during decoding, so the class can't change in between.)
    fn is_member_slot(&mut self, class: &Rc<TypeObject>, name: &SharedStr) -> bool {
        let key = Rc::as_ptr(class);
        if self
            .member_slots
            .iter()
            .any(|(c, n)| *c == key && n.as_ref() == name.as_ref())
        {
            return true;
        }
        let yes = classes::is_member_slot(class, name);
        if yes && self.member_slots.len() < 64 {
            self.member_slots.push((key, name.clone()));
        }
        yes
    }

    /// Whether a container of node `node`, with `count` strong references,
    /// is reachable only through the `holders` references the caller
    /// accounts for and its one memo slot. Then its storage may move, and
    /// the memo slot (returned, when there is one) must be spent.
    fn movable(&self, count: usize, node: NodeId, holders: usize) -> Option<Option<u32>> {
        if self.keep_memo {
            return None;
        }
        let node = self
            .nodes
            .get(usize::try_from(node.checked_sub(1)?).ok()?)?;
        match node.memo {
            UNMEMOIZED => (count == holders).then_some(None),
            MEMOIZED_TWICE => None,
            slot => (count == holders + 1).then_some(Some(slot)),
        }
    }

    /// `sys.intern(name)`, remembered for this stream: every instance's
    /// state usually names the same memoized strings.
    fn intern(&mut self, name: &SharedStr) -> SharedStr {
        if let Some((_, interned)) = self
            .interned
            .iter()
            .find(|(seen, _)| SharedStr::ptr_eq(seen, name))
        {
            return interned.clone();
        }
        let interned = crate::stdlib::sys::intern_shared(name);
        if self.interned.len() < 64 {
            self.interned.push((name.clone(), interned.clone()));
        }
        interned
    }

    /// `inst.__dict__[sys.intern(key)] = value` for every item, moving the
    /// state's storage when nothing else can reach it.
    fn apply_dict_state(
        &mut self,
        instance: &crate::types::PyInstance,
        state: &RefCell<DictData>,
        movable: bool,
    ) -> Option<()> {
        if movable {
            // The unpickled state holds arbitrary objects, so the
            // instance can no longer be left untracked; track it before
            // publishing a table that bypasses the write barrier (the
            // record is retired with it).
            instance.ensure_gc_tracked();
            let mut state = state.borrow_mut();
            let table: &mut DictMap = &mut state;
            // An interned key is equal to the key it replaces and has the
            // same hash, so the table stays valid.
            for (key, _) in table.iter_mut2() {
                let Object::Str(name) = &key.0 else {
                    return None;
                };
                key.0 = Object::Str(self.intern(name));
            }
            let mut attributes = instance.dict_cell().borrow_mut();
            let attributes: &mut DictMap = &mut attributes;
            if attributes.is_empty() {
                // The state keeps the instance's empty table and its
                // capacity, for reuse (see `spare_dicts`).
                std::mem::swap(attributes, table);
                return Some(());
            }
            attributes.try_reserve(table.len()).ok()?;
            attributes.extend(table.drain(..));
            return Some(());
        }
        let state = state.borrow();
        let mut attributes = instance.dict_cell().borrow_mut();
        attributes.try_reserve(state.len()).ok()?;
        for (key, value) in state.iter() {
            let Object::Str(name) = &key.0 else {
                return None;
            };
            let name = self.intern(name);
            attributes.insert(DictKey(Object::Str(name)), value.clone());
        }
        Some(())
    }

    fn build(&mut self, target: &Entry, state: Entry) -> Option<()> {
        let (state, state_node) = state;
        // The instance takes the state's items, so it must be free to
        // change, and the state can't reach it.
        let height = self.hold(state_node)?;
        match &state {
            Object::Dict(dict) => {
                // Held by `state` and by `containers`.
                let movable = self.movable(Rc::strong_count(dict), state_node, 2);
                self.build_from(target, height, Some(dict), None, [movable, None], None)
            }
            Object::Tuple(pair) if pair.len() == 2 => {
                let [first, second] = self
                    .nodes
                    .get(usize::try_from(state_node.checked_sub(1)?).ok()?)?
                    .pair;
                let (dict, slots) = state_dicts(&pair[0], &pair[1])?;
                // The items move only when nothing else can reach the pair.
                let count = crate::shared_value::ThinArc::strong_count(pair);
                let Some(pair_slot) = self.movable(count, state_node, 1) else {
                    return self.build_from(target, height, dict, Some(slots), [None, None], None);
                };
                // Each item is held by the pair and by `containers`.
                let moves = [
                    dict.and_then(|d| self.movable(Rc::strong_count(d), first, 2)),
                    self.movable(Rc::strong_count(slots), second, 2),
                ];
                self.build_from(target, height, dict, Some(slots), moves, pair_slot)
            }
            _ => None,
        }
    }

    /// TUPLE2, MEMOIZE, and BUILD, the way the pickler writes a state with
    /// `__slots__`, without creating the pair. Its memo slot is spent from
    /// the start, so reading it returns to the full unpickler.
    fn build_pair(&mut self, stack: &mut Vec<Entry>, marks: &[usize]) -> Option<()> {
        let second = pop(stack, marks)?;
        let first = pop(stack, marks)?;
        // The pair takes its items.
        let height = 1 + self.hold(first.1)?.max(self.hold(second.1)?);
        if height > MAX_DEPTH {
            return None;
        }
        push(&mut self.memo, (Object::None, SPENT))?;
        let (dict, slots) = state_dicts(&first.0, &second.0)?;
        // Each item is held by `first` or `second` and by `containers`.
        let moves = [
            dict.and_then(|d| self.movable(Rc::strong_count(d), first.1, 2)),
            self.movable(Rc::strong_count(slots), second.1, 2),
        ];
        self.build_from(top(stack, marks)?, height, dict, Some(slots), moves, None)
    }

    /// BUILD for the state dictionaries `dict` and `slots`, whose state is
    /// `height` high. `moves` tells, for each, whether its storage may move
    /// (and its memo slot, which is then spent, as is `pair_slot`).
    fn build_from(
        &mut self,
        target: &Entry,
        height: u32,
        dict: Option<&Rc<RefCell<DictData>>>,
        slots: Option<&Rc<RefCell<DictData>>>,
        moves: [Option<Option<u32>>; 2],
        pair_slot: Option<u32>,
    ) -> Option<()> {
        let (Object::Instance(instance), target) = target else {
            return None;
        };
        let class = instance.cls();
        let has_dict = self
            .classes
            .iter()
            .find(|plain| Rc::ptr_eq(&plain.class, &class))?
            .has_dict;
        if let Some(dict) = dict {
            let dict = dict.borrow();
            if !dict.keys().all(|key| matches!(key.0, Object::Str(_)))
                || (!dict.is_empty() && !has_dict)
            {
                return None;
            }
        }
        if let Some(slots) = slots {
            // `setattr` must reach a member descriptor of `__slots__`.
            for key in slots.borrow().keys() {
                let Object::Str(name) = &key.0 else {
                    return None;
                };
                if !self.is_member_slot(&class, name) {
                    return None;
                }
            }
        }
        self.grow(*target, height)?;

        // A state container that nothing else can reach gives its storage
        // to the instance. Its memo slot is spent, and so is the pair's:
        // reading either would see the emptied container.
        let [move_dict, move_slots] = moves.map(|movable| movable.is_some());
        let spent = if move_dict || move_slots {
            [pair_slot, moves[0].flatten(), moves[1].flatten()]
        } else {
            [None; 3]
        };
        if let Some(dict) = dict {
            if !dict.borrow().is_empty() {
                self.apply_dict_state(instance, dict, move_dict)?;
            }
        }
        if let Some(slots) = slots {
            // `setattr(inst, key, value)` on a verified member descriptor,
            // whose write barrier tracks a deferred instance at its first
            // non-atomic value.
            if slots.borrow().iter().any(|(_, v)| !v.is_gc_atomic()) {
                instance.ensure_gc_tracked();
            }
            let mut storage = instance.slots.borrow_mut();
            if move_slots && storage.get_index(0).is_none() {
                // Into empty storage, the distinct keys in order: the
                // result of setting each in turn, built in one step. The
                // emptied dictionary keeps its capacity for reuse.
                let mut data = slots.borrow_mut();
                let data: &mut DictMap = &mut data;
                let mut entries = Vec::new();
                entries.try_reserve_exact(data.len()).ok()?;
                entries.extend(data.drain(..));
                *storage = crate::types::SlotStorage::from_entries(entries);
            } else if move_slots {
                let data = std::mem::take(&mut *slots.borrow_mut());
                for (key, value) in data {
                    let Object::Str(name) = &key.0 else {
                        return None;
                    };
                    storage.insert_shared(name, value);
                }
            } else {
                for (key, value) in slots.borrow().iter() {
                    let Object::Str(name) = &key.0 else {
                        return None;
                    };
                    storage.insert_shared(name, value.clone());
                }
            }
        }
        for slot in spent.into_iter().flatten() {
            *self.memo.get_mut(slot as usize)? = (Object::None, SPENT);
        }
        // A moved state dictionary is now empty and out of reach, so the
        // next EMPTY_DICT can reuse it. (It remains in `containers`.)
        for (moved, dict) in [(move_dict, dict), (move_slots, slots)] {
            if let (true, Some(dict)) = (moved, dict) {
                if self.spare_dicts.len() < 64 {
                    self.spare_dicts.push(dict.clone());
                }
            }
        }
        Some(())
    }

    #[allow(clippy::too_many_lines)]
    fn parse(
        &mut self,
        data: &[u8],
        stack: &mut Vec<Entry>,
        marks: &mut Vec<usize>,
    ) -> Option<Entry> {
        // (A stream of protocol 0 or 1 has no PROTO header.)
        let start = if self.proto >= 2 { 2 } else { 0 };
        if start != 0 {
            self.opcode(0x80);
        }
        let mut reader = Reader::new(data, start);
        stack.try_reserve(64).ok()?;
        self.memo.try_reserve(data.len() / 16).ok()?;
        self.nodes.try_reserve(data.len() / 16).ok()?;
        loop {
            let opcode = reader.byte()?;
            self.opcode(opcode);
            // Every arm pushes its own result: a value that passes through a
            // shared temporary (or an `Option`) is copied with unaligned
            // loads that stall on the stores that just wrote it.
            match opcode {
                b'.' => {
                    return (marks.is_empty() && stack.len() == 1)
                        .then(|| stack.pop())
                        .flatten()
                        // A class is only ever the operand of NEWOBJ, a
                        // function or a base that of REDUCE.
                        .filter(|(_, node)| *node < FIRST_MARK);
                }
                0x95 => reader.frame()?,
                b'(' => push(&mut *marks, stack.len())?,
                0x94 => self.memoize(top(&*stack, &*marks)?)?,
                b'h' => self.push_memo(stack, usize::from(reader.byte()?))?,
                b'j' => self.push_memo(stack, usize::try_from(reader.u32()?).ok()?)?,
                b'N' => push_entry!(stack, Object::None),
                0x88 => push_entry!(stack, Object::Bool(true)),
                0x89 => push_entry!(stack, Object::Bool(false)),
                b'K' => {
                    let value = i64::from(reader.byte()?);
                    push_entry!(stack, Object::Int(value));
                }
                b'M' => {
                    let value = u16::from_le_bytes(reader.read(2)?.try_into().ok()?);
                    push_entry!(stack, Object::Int(i64::from(value)));
                }
                b'J' => {
                    let value = i32::from_le_bytes(reader.read(4)?.try_into().ok()?);
                    push_entry!(stack, Object::Int(i64::from(value)));
                }
                0x8a | 0x8b => {
                    let size = if opcode == 0x8a {
                        usize::from(reader.byte()?)
                    } else {
                        let size = i32::from_le_bytes(reader.read(4)?.try_into().ok()?);
                        usize::try_from(size).ok()?
                    };
                    let bytes = reader.read(size)?;
                    let value = Object::int_from_bigint(BigInt::from_signed_bytes_le(bytes));
                    push_entry!(stack, value);
                }
                b'G' => {
                    let value = f64::from_be_bytes(reader.read(8)?.try_into().ok()?);
                    let value = crate::object::tag_unpacked_nan(value);
                    push_entry!(stack, Object::Float(value));
                }
                0x8c | b'X' | 0x8d => {
                    let size = match opcode {
                        0x8c => usize::from(reader.byte()?),
                        b'X' => usize::try_from(reader.u32()?).ok()?,
                        _ => reader.size64()?,
                    };
                    let bytes = reader.read(size)?;
                    // Surrogate-pass strings stay on the existing WStr path.
                    let text = if bytes.is_ascii() {
                        // SAFETY: ASCII text is valid UTF-8.
                        unsafe { std::str::from_utf8_unchecked(bytes) }
                    } else {
                        std::str::from_utf8(bytes).ok()?
                    };
                    let text = SharedStr::from(text);
                    push_entry!(stack, Object::Str(text));
                    self.memoize_next(&mut reader, stack)?;
                }
                b'C' | b'B' | 0x8e => {
                    let size = match opcode {
                        b'C' => usize::from(reader.byte()?),
                        b'B' => usize::try_from(reader.u32()?).ok()?,
                        _ => reader.size64()?,
                    };
                    let value = Object::new_bytes(reader.read(size)?);
                    push_entry!(stack, value);
                    self.memoize_next(&mut reader, stack)?;
                }
                // BYTEARRAY8: a new bytearray of the bytes.
                0x96 => {
                    let size = reader.size64()?;
                    let value = Object::new_bytearray(reader.read(size)?);
                    push_entry!(stack, value);
                    self.memoize_next(&mut reader, stack)?;
                }
                b']' => {
                    self.empty_list(stack)?;
                    self.memoize_next(&mut reader, stack)?;
                }
                b'}' => {
                    self.empty_dict(stack)?;
                    self.memoize_next(&mut reader, stack)?;
                }
                b')' => {
                    let node = self.node(1, [LEAF; 2])?;
                    push(stack, (Object::new_tuple(Vec::new()), node))?;
                }
                // The pickler writes a state with `__slots__` this way.
                0x86 if !self.keep_memo && reader.next_is([0x94, BUILD]) => {
                    reader.pos += 2;
                    self.opcode(0x94);
                    self.opcode(BUILD);
                    self.build_pair(stack, &*marks)?;
                }
                0x85..=0x87 => {
                    let count = usize::from(opcode - 0x84);
                    let begin = stack.len().checked_sub(count)?;
                    if marks.last().is_some_and(|mark| begin < *mark) {
                        return None;
                    }
                    self.tuple(stack, begin)?;
                    self.memoize_next(&mut reader, stack)?;
                }
                b't' => {
                    let mark = marks.pop()?;
                    if mark > stack.len() {
                        return None;
                    }
                    // (An unpickler object's memo would have to hold the
                    // arguments themselves.)
                    // (Only a stream below protocol 2 calls `_reconstructor`.)
                    if self.keep_memo || self.proto >= 2 || !Self::recon_args(stack, mark) {
                        self.tuple(stack, mark)?;
                    }
                    self.memoize_next(&mut reader, stack)?;
                }
                b'a' => {
                    let begin = stack.len().checked_sub(1)?;
                    self.extend(stack, begin, &*marks)?;
                }
                b'e' => {
                    let mark = marks.pop()?;
                    self.extend(stack, mark, &*marks)?;
                }
                b's' => {
                    let begin = stack.len().checked_sub(2)?;
                    self.setitems(stack, begin, &*marks)?;
                }
                b'u' => {
                    let mark = marks.pop()?;
                    self.setitems(stack, mark, &*marks)?;
                }
                STACK_GLOBAL => {
                    let (name, _) = pop(&mut *stack, &*marks)?;
                    let (module, _) = pop(&mut *stack, &*marks)?;
                    let class = self.global(&module, &name)?;
                    push(stack, class)?;
                    self.memoize_next(&mut reader, stack)?;
                }
                NEWOBJ => {
                    let args = pop(&mut *stack, &*marks)?;
                    let class = pop(&mut *stack, &*marks)?;
                    self.newobj(stack, class, args)?;
                    self.memoize_next(&mut reader, stack)?;
                }
                BUILD => {
                    let state = pop(&mut *stack, &*marks)?;
                    self.build(top(&*stack, &*marks)?, state)?;
                }
                // The operations of a stream below protocol 4, and all that
                // retain the full unpickler.
                _ => self.legacy_op(opcode, &mut reader, stack, marks)?,
            }
        }
    }

    /// The operations that only a pickler below protocol 4 writes, kept out
    /// of [`Self::parse`]'s loop so that a protocol 4 or 5 stream's
    /// operations stay close together.
    #[inline(never)]
    fn legacy_op(
        &mut self,
        opcode: u8,
        reader: &mut Reader<'_>,
        stack: &mut Vec<Entry>,
        marks: &mut Vec<usize>,
    ) -> Option<()> {
        match opcode {
            b'R' => {
                let args = pop(&mut *stack, &*marks)?;
                let callable = pop(&mut *stack, &*marks)?;
                self.reduce(stack, callable, args)?;
                self.memoize_next(reader, stack)?;
            }
            // BINPUT, LONG_BINPUT and PUT: the next memo slot only, as
            // the pickler numbers them.
            b'p'..=b'r' => {
                let slot = match opcode {
                    b'q' => usize::from(reader.byte()?),
                    b'r' => usize::try_from(reader.u32()?).ok()?,
                    _ => reader.slot_line()?,
                };
                if slot != self.base_len + self.memo.len() {
                    return None;
                }
                self.memoize(top(&*stack, &*marks)?)?;
            }
            b'g' => {
                let slot = reader.slot_line()?;
                self.push_memo(stack, slot)?;
            }
            GLOBAL => {
                let module = std::str::from_utf8(reader.line()?).ok()?;
                let name = std::str::from_utf8(reader.line()?).ok()?;
                let class = self.global_named(module, name)?;
                push(stack, class)?;
                self.memoize_next(reader, stack)?;
            }
            // INT (protocol 0's booleans too) and LONG.
            b'I' | b'L' => {
                let line = reader.line()?;
                let value = match (opcode, line) {
                    (b'I', b"01") => Object::Bool(true),
                    (b'I', b"00") => Object::Bool(false),
                    (b'L', [digits @ .., b'L']) => decimal(digits)?,
                    _ => decimal(line)?,
                };
                push(stack, (value, LEAF))?;
            }
            b'F' => {
                let value = crate::object::tag_nan(float_line(reader.line()?)?);
                push_entry!(stack, Object::Float(value));
            }
            b'V' => {
                let text = raw_unicode(reader.line()?)?;
                push(stack, (Object::Str(SharedStr::from(text.as_str())), LEAF))?;
                self.memoize_next(reader, stack)?;
            }
            // DICT and LIST over no items, as protocol 0 opens a
            // container.
            b'd' | b'l' => {
                if marks.pop()? != stack.len() {
                    return None;
                }
                if opcode == b'd' {
                    self.empty_dict(stack)?;
                } else {
                    self.empty_list(stack)?;
                }
                self.memoize_next(reader, stack)?;
            }
            // REDUCE of other callables, NEWOBJ_EX, persistent IDs, external
            // buffers, Python 2's strings, and all other operations retain
            // the full unpickler.
            _ => return None,
        }
        Some(())
    }

    /// Publish the accepted result. Every container that the result can
    /// reach is registered with the cycle collector: even an acyclic decoded
    /// container can acquire a cycle through later mutation. Releasing the
    /// memo and the spare dictionaries first leaves the result's references
    /// as the only ones beyond `containers`' own.
    fn finish(&mut self, root: Object) -> Object {
        self.memo.clear();
        self.spare_dicts.clear();
        for value in self.containers.drain(..) {
            let reachable = match &value {
                Object::List(list) => Rc::strong_count(list) > 1,
                Object::Dict(dict) => Rc::strong_count(dict) > 1,
                Object::Instance(instance) => Rc::strong_count(instance) > 1,
                _ => false,
            };
            if reachable {
                crate::gc_trace::track_built(&value);
            }
        }
        root
    }
}

#[cfg(test)]
fn decode(
    data: &[u8],
    validate: impl FnOnce(&Opcodes) -> bool,
    context: &dyn Fn() -> Option<DecodeContext>,
) -> Option<Object> {
    decode_for(data, validate, context, false, true, None).map(|(root, _)| root)
}

/// The value the pickle `data` holds, built with no Python code run, once
/// `validate` accepts the opcodes it used. With `keep_memo` (an unpickler
/// object's load), the memo's values too, in slot order, as the
/// unpickler's memo holds them after the load. `fix_imports` is the
/// unpickler's, for a stream below protocol 3 that names a class. `base`
/// is the memo that unpickler's earlier loads left; the values given are
/// those that come after it.
fn decode_for(
    data: &[u8],
    validate: impl FnOnce(&Opcodes) -> bool,
    context: &dyn Fn() -> Option<DecodeContext>,
    keep_memo: bool,
    fix_imports: bool,
    base: Option<Rc<RefCell<Vec<Object>>>>,
) -> Option<(Object, Vec<Object>)> {
    // A PROTO header of protocol 2 or later, or (protocols 0 and 1) none.
    let proto = match data {
        [0x80, proto @ 2..=5, _, ..] => *proto,
        [] | [0x80, ..] => return None,
        _ => 0,
    };
    let mut scratch = Scratch::take();
    let mut decoder = Decoder::new(context, &mut scratch, keep_memo, proto, fix_imports, base);
    let result = decoder
        .parse(data, &mut scratch.stack, &mut scratch.marks)
        // The code of the Python functions that the stream's instructions
        // would run is checked once the stream proves supported. Rejecting
        // it then discards what was built.
        .filter(|_| validate(&decoder.opcodes))
        .and_then(|(root, _)| {
            let mut memo = Vec::new();
            if keep_memo {
                memo.try_reserve_exact(decoder.memo.len()).ok()?;
                memo.extend(decoder.memo.iter().map(|(value, _)| value.clone()));
            }
            Some((decoder.finish(root), memo))
        });
    decoder.recycle(&mut scratch);
    scratch.keep();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(data: &[u8]) -> Option<Object> {
        super::decode(data, |_| true, &|| None)
    }

    #[test]
    fn decoded_strings_keep_utf8_and_memo_aliases() {
        let _gil = crate::gil::hold_gil();
        let empty = decode(b"\x80\x05\x8c\x00.").unwrap();
        assert!(matches!(empty, Object::Str(value) if value.is_empty()));
        let result = decode(b"\x80\x05]\x94(\x8c\x05\xc3\xa9\xe2\x82\xac\x94h\x01e.").unwrap();
        let Object::List(items) = result else {
            panic!("expected list");
        };
        let items = items.borrow();
        assert_eq!(items.len(), 2);
        assert!(items[0].is_same(&items[1]));
        assert!(matches!(&items[0], Object::Str(value) if value.as_ref() == "é€"));
    }

    #[test]
    fn decode_scalars_frames_and_memo_aliases() {
        let _gil = crate::gil::hold_gil();
        assert!(matches!(decode(b"\x80\x04N."), Some(Object::None)));
        let value = decode(b"\x80\x05\x95\x04\0\0\0\0\0\0\0K\x07\x85.").unwrap();
        let Object::Tuple(tuple) = value else {
            panic!("expected tuple");
        };
        assert_eq!(tuple.len(), 1);
        assert!(matches!(tuple[0], Object::Int(7)));
        let value = decode(b"\x80\x05]\x94(]\x94h\x01e.").unwrap();
        let Object::List(list) = value else {
            panic!("expected list");
        };
        let list = list.borrow();
        assert_eq!(list.len(), 2);
        assert!(list[0].is_same(&list[1]));
    }

    #[test]
    fn preflight_rejects_cycles_deep_graphs_and_unsupported_keys() {
        let _gil = crate::gil::hold_gil();
        for data in [
            &b"\x80\x05]\x94h\x00a."[..],
            &b"\x80\x05]\x94(h\x00\x85e."[..],
            &b"\x80\x05}]K\x01s."[..],
            &b"\x80\x05})K\x01s."[..],
            // A list that another list holds can't change (conservatively,
            // although this one would not form a cycle).
            &b"\x80\x05]\x94]\x94ah\x01K\x01a\x86."[..],
        ] {
            assert!(decode(data).is_none(), "{data:?}");
        }
        let mut deep = b"\x80\x05)".to_vec();
        deep.extend(std::iter::repeat_n(0x85, 129));
        deep.push(b'.');
        assert!(decode(&deep).is_none());
    }

    #[test]
    fn preflight_rejects_bad_frames_arguments_and_text() {
        for data in [
            &b"\x80\x05\x95\xff\xff\xff\xff\xff\xff\xff\x7fN."[..],
            &b"\x80\x05\x95\x02\0\0\0\0\0\0\0G\0\0\0\0\0\0\0\0."[..],
            &b"\x80\x05h\0."[..],
            &b"\x80\x05\x8c\x01\xff."[..],
            &b"\x80\x05\x8b\xff\xff\xff\xff."[..],
            &b"\x80\x05e."[..],
            &b"\x80\x05(N."[..],
            &b"\x80\x05N"[..],
            &b"\x80\x06N."[..],
            &b"\x80\x01N."[..],
            &b""[..],
            &b"g7\n."[..],
            &b"I1x\n."[..],
            &b"Fone\n."[..],
            &b"V\\u12\n."[..],
            // A memo slot out of step, a Python 2 string, an extension
            // code and a persistent ID are the pure engine's.
            &b"]q\x05."[..],
            &b"S'abc'\n."[..],
            &b"\x82\x01."[..],
            &b"\x80\x02K\x01Q."[..],
        ] {
            assert!(decode(data).is_none(), "{data:?}");
        }
    }

    #[test]
    fn decode_streams_below_protocol_four() {
        let _gil = crate::gil::hold_gil();
        assert!(matches!(decode(b"\x80\x03N."), Some(Object::None)));
        assert!(matches!(decode(b"N."), Some(Object::None)));
        assert!(matches!(decode(b"I01\n."), Some(Object::Bool(true))));
        assert!(matches!(decode(b"L-12L\n."), Some(Object::Int(-12))));
        assert!(matches!(decode(b"F1.5\n."), Some(Object::Float(v)) if v == 1.5));
        // `[7, 'a\\b\n', <the list's first string again>]` at protocol 0.
        let value = decode(b"(lp0\nI7\naVa\\u005cb\\u000a\np1\nag1\na.").unwrap();
        let Object::List(list) = value else {
            panic!("expected list");
        };
        let list = list.borrow();
        assert_eq!(list.len(), 3);
        assert!(matches!(list[0], Object::Int(7)));
        assert!(matches!(&list[1], Object::Str(text) if &**text == "a\\b\n"));
        assert!(list[1].is_same(&list[2]));
        // A protocol 2 tuple with `BINPUT` slots in order.
        let value = decode(b"\x80\x02]q\x00K\x01ah\x00\x86q\x01.").unwrap();
        let Object::Tuple(tuple) = value else {
            panic!("expected tuple");
        };
        assert!(tuple[0].is_same(&tuple[1]));
    }
}
