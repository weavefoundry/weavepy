//! `logging`'s two busiest steps for the plain case: filling a
//! `LogRecord` (`LogRecord.__init__` stores 21 attributes, most of them
//! worked out by Python helpers) and rendering one through a `%`-style
//! `Formatter`. `logging/__init__.py` asks for them once, through
//! `_log_natives(globals())`, and calls each at the start of the Python
//! method it stands in for, whose body answers whatever these leave: a
//! class that overrides a step, a helper someone replaced (`time.time_ns`
//! under a mock), an argument whose formatting runs Python, an exception to
//! print, or a trace or profile hook that would see the calls.

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::error::{type_error, RuntimeError};
use crate::inst_dict::{PosMemo, SharedKeys};
use crate::object::{BuiltinFn, DictData, LeafProbe, Object, StrKey, StrKeyHashed};
use crate::shared_value::SharedStr;
use crate::sync::{Rc, RefCell};
use crate::types::{PyInstance, TypeObject};

type Dict = Rc<RefCell<DictData>>;

/// The attributes `LogRecord.__init__` stores, in its order.
const FIELDS: [&str; 21] = [
    "name",
    "msg",
    "args",
    "levelname",
    "levelno",
    "pathname",
    "filename",
    "module",
    "exc_info",
    "exc_text",
    "stack_info",
    "lineno",
    "funcName",
    "created",
    "msecs",
    "relativeCreated",
    "thread",
    "threadName",
    "processName",
    "process",
    "taskName",
];

/// An attribute's name, its hash and where it was last found.
struct Attr {
    name: SharedStr,
    hash: i64,
    at: PosMemo,
}

impl Attr {
    fn new(name: &str) -> Self {
        Self {
            name: shared(name),
            hash: crate::object::py_str_hash(name),
            at: PosMemo::new(),
        }
    }

    fn of(&self, inst: &PyInstance) -> Option<Object> {
        inst.attr_get_memo(&self.name, self.hash, &self.at)
    }
}

/// A module's name, its hash and the entry it was last found at.
struct Global {
    dict: Dict,
    name: SharedStr,
    hash: i64,
    at: AtomicU32,
}

impl Global {
    fn new(dict: &Dict, name: &str) -> Self {
        // (The dictionary's own key, whose text a later look finds at the
        // same address.)
        let own = dict.try_borrow().ok().and_then(|d| {
            let (k, _) = d.get_index(d.get_index_of(&StrKey(name))?)?;
            match &k.0 {
                Object::Str(s) => Some(s.clone()),
                _ => None,
            }
        });
        Self {
            dict: dict.clone(),
            name: own.unwrap_or_else(|| shared(name)),
            hash: crate::object::py_str_hash(name),
            at: AtomicU32::new(0),
        }
    }

    /// `f` of the name's value; `None` when it is unset.
    fn with<R>(&self, f: impl FnOnce(&Object) -> R) -> Option<R> {
        let d = self.dict.try_borrow().ok()?;
        if let Some((k, v)) = d.get_index(self.at.load(Ordering::Relaxed) as usize) {
            if matches!(&k.0, Object::Str(s) if SharedStr::ptr_eq(s, &self.name) || **s == *self.name)
            {
                return Some(f(v));
            }
        }
        let i = d.get_index_of(&StrKeyHashed {
            s: &self.name,
            hash: self.hash,
        })?;
        self.at.store(i as u32, Ordering::Relaxed);
        d.get_index(i).map(|(_, v)| f(v))
    }

    fn get(&self) -> Option<Object> {
        self.with(Object::clone)
    }

    /// The name's truth, a plain flag's.
    fn flag(&self) -> Option<bool> {
        self.with(|v| match v {
            Object::Bool(b) => Some(*b),
            Object::Int(n) => Some(*n != 0),
            Object::None => Some(false),
            _ => None,
        })?
    }
}

/// The attributes `Formatter.format` reads, each found where it last was.
struct Reads {
    converter: Attr,
    fmt: Attr,
    style: Attr,
    datefmt: Attr,
    style_fmt: Attr,
    defaults: Attr,
    exc_info: Attr,
    exc_text: Attr,
    stack_info: Attr,
    msg: Attr,
    args: Attr,
    created: Attr,
    msecs: Attr,
    thread_name: Attr,
}

/// A template's text and the names of its `%(name)s` keys, in order.
type Template = (SharedStr, Rc<Vec<Attr>>);

/// What the two natives check the module and its neighbors against: the
/// helpers as they were when `logging` was imported.
struct State {
    log_threads: Global,
    log_multiprocessing: Global,
    log_processes: Global,
    log_asyncio_tasks: Global,
    start_time: Global,
    level_to_name: Global,
    modules: Global,
    active: Global,
    /// Each name's value when `logging` was imported: read again on every
    /// call.
    stock: Vec<(Global, Object)>,
    /// `threading.Thread.__dict__["name"]`.
    thread_name: Object,
    mapping: Rc<TypeObject>,
    localtime: Object,
    gmtime: Object,
    percent_style: Rc<TypeObject>,
    /// `(name, value)` of the methods a formatter's, a style's and a
    /// record's class must answer with, and the version of the class that
    /// last did.
    formatter: ([(&'static str, Object); 3], AtomicU64),
    style: ([(&'static str, Object); 3], AtomicU64),
    record: ([(&'static str, Object); 1], AtomicU64),
    /// The version of the class whose instances last took plain stores of
    /// [`FIELDS`], and of the thread class that keeps `Thread.name`.
    stores: AtomicU64,
    thread: AtomicU64,
    /// The version of the class whose names last began with [`FIELDS`] in
    /// order, and its names table's address.
    in_order: (AtomicU64, AtomicUsize),
    fields: [SharedStr; 21],
    message: SharedStr,
    asctime: SharedStr,
    reads: Reads,
    main_process: Object,
    /// The last path's `(path, filename, module)`.
    last_path: parking_lot::Mutex<Option<(SharedStr, Object, Object)>>,
    last_template: parking_lot::Mutex<Option<Template>>,
}

fn get(d: &Dict, name: &str) -> Option<Object> {
    d.try_borrow().ok()?.get(&StrKey(name)).cloned()
}

fn shared(name: &str) -> SharedStr {
    match Object::interned_str(name) {
        Object::Str(s) => s,
        _ => SharedStr::from(name),
    }
}

/// `_log_natives(globals)`: `(fill_record, format_record)`, or `None` where
/// the module isn't laid out as expected.
pub(crate) fn log_natives(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Dict(globals)] = args else {
        return Err(type_error("_log_natives() expects logging's globals"));
    };
    let Some(state) = State::new(globals) else {
        return Ok(Object::None);
    };
    let state = Rc::new(state);
    let other = state.clone();
    let native =
        |name: &'static str,
         call: Box<dyn Fn(&[Object]) -> Result<Object, RuntimeError> + Send + Sync>| {
            let b = Rc::new(BuiltinFn {
                name,
                binds_instance: false,
                call,
                call_kw: None,
            });
            // (Neither runs Python code.)
            crate::leaf_builtins::register(&b);
            Object::Builtin(b)
        };
    Ok(Object::new_tuple(vec![
        native(
            "_fill_record",
            Box::new(move |a| Ok(Object::Bool(state.fill(a).is_some()))),
        ),
        native(
            "_format_record",
            Box::new(move |a| Ok(other.format(a).unwrap_or(Object::None))),
        ),
    ]))
}

impl State {
    fn new(globals: &Dict) -> Option<Self> {
        let module = |name: &str| match get(globals, name) {
            Some(Object::Module(m)) => Some(m.dict.clone()),
            _ => None,
        };
        let class = |name: &str| match get(globals, name) {
            Some(Object::Type(t)) => Some(t),
            _ => None,
        };
        let (time, os, sys, threading) = (
            module("time")?,
            module("os")?,
            module("sys")?,
            module("threading")?,
        );
        let path = match get(&os, "path")? {
            Object::Module(m) => m.dict.clone(),
            _ => return None,
        };
        // (The file name is cut from a POSIX path.)
        if !matches!(get(&path, "__name__"), Some(Object::Str(s)) if &*s == "posixpath") {
            return None;
        }
        let abc = match (get(globals, "collections")?, "abc") {
            (Object::Module(m), name) => match get(&m.dict, name)? {
                Object::Module(m) => m.dict.clone(),
                _ => return None,
            },
            _ => return None,
        };
        let Some(Object::Type(mapping)) = get(&abc, "Mapping") else {
            return None;
        };
        let Some(Object::Type(thread)) = get(&threading, "Thread") else {
            return None;
        };
        let sys = Global::new(&sys, "modules");
        let mut stock = Vec::new();
        for (d, names) in [
            (globals, &["getLevelName", "time", "os", "threading"][..]),
            (&time, &["time_ns", "strftime"]),
            (&os, &["getpid", "path"]),
            (&path, &["basename", "splitext"]),
            (&threading, &["get_ident", "current_thread"]),
        ] {
            for &name in names {
                stock.push((Global::new(d, name), get(d, name)?));
            }
        }
        let (formatter, style, record) = (
            class("Formatter")?,
            class("PercentStyle")?,
            class("LogRecord")?,
        );
        let method = |t: &TypeObject, name: &'static str| t.lookup(name).map(|f| (name, f));
        Some(Self {
            log_threads: Global::new(globals, "logThreads"),
            log_multiprocessing: Global::new(globals, "logMultiprocessing"),
            log_processes: Global::new(globals, "logProcesses"),
            log_asyncio_tasks: Global::new(globals, "logAsyncioTasks"),
            start_time: Global::new(globals, "_startTime"),
            level_to_name: Global::new(globals, "_levelToName"),
            modules: sys,
            active: Global::new(&threading, "_active"),
            thread_name: thread.lookup("name")?,
            mapping,
            localtime: get(&time, "localtime")?,
            gmtime: get(&time, "gmtime")?,
            formatter: (
                [
                    method(&formatter, "usesTime")?,
                    method(&formatter, "formatMessage")?,
                    method(&formatter, "formatTime")?,
                ],
                AtomicU64::new(0),
            ),
            style: (
                [
                    method(&style, "format")?,
                    method(&style, "_format")?,
                    method(&style, "usesTime")?,
                ],
                AtomicU64::new(0),
            ),
            record: ([method(&record, "getMessage")?], AtomicU64::new(0)),
            percent_style: style,
            stock,
            stores: AtomicU64::new(0),
            thread: AtomicU64::new(0),
            in_order: (AtomicU64::new(0), AtomicUsize::new(0)),
            fields: FIELDS.map(shared),
            message: shared("message"),
            asctime: shared("asctime"),
            main_process: Object::interned_str("MainProcess"),
            last_path: parking_lot::Mutex::new(None),
            last_template: parking_lot::Mutex::new(None),
            reads: Reads {
                converter: Attr::new("converter"),
                fmt: Attr::new("_fmt"),
                style: Attr::new("_style"),
                datefmt: Attr::new("datefmt"),
                style_fmt: Attr::new("_fmt"),
                defaults: Attr::new("_defaults"),
                exc_info: Attr::new("exc_info"),
                exc_text: Attr::new("exc_text"),
                stack_info: Attr::new("stack_info"),
                msg: Attr::new("msg"),
                args: Attr::new("args"),
                created: Attr::new("created"),
                msecs: Attr::new("msecs"),
                thread_name: Attr::new("_name"),
            },
        })
    }

    /// Whether every helper is still the one `logging` was imported with.
    fn stock_helpers(&self) -> bool {
        self.stock
            .iter()
            .all(|(g, want)| g.with(|v| v.is_same(want)) == Some(true))
    }

    /// `_fill_record(self, name, level, pathname, lineno, msg, args,
    /// exc_info, func, sinfo)`: `LogRecord.__init__`'s stores, or `None`
    /// with nothing stored.
    fn fill(&self, a: &[Object]) -> Option<()> {
        let [Object::Instance(rec), name, level, path, lineno, msg, args, exc_info, func, sinfo] =
            a
        else {
            return None;
        };
        let (Object::Int(_), Object::Str(path_s)) = (level, path) else {
            return None;
        };
        if crate::trace::any_observers_active()
            || crate::object::exotic_str_keys_possible()
            || !self.stock_helpers()
            || !self.plain_stores(rec)
        {
            return None;
        }
        let args = match args {
            Object::None => Object::None,
            Object::Tuple(t) => match &t[..] {
                [Object::Dict(d)] if !d.try_borrow().ok()?.is_empty() => t[0].clone(),
                [Object::Instance(i)] => {
                    if crate::stdlib::abc_mod::abc_instance_cached(&self.mapping, &i.cls())? {
                        return None;
                    }
                    args.clone()
                }
                [] | [_, _, ..] => args.clone(),
                // (No mapping.)
                [Object::None
                | Object::Bool(_)
                | Object::Int(_)
                | Object::Long(_)
                | Object::Float(_)
                | Object::Str(_)
                | Object::Bytes(_)
                | Object::List(_)
                | Object::Tuple(_)
                | Object::Dict(_)] => args.clone(),
                _ => return None,
            },
            _ => return None,
        };
        let (threads, multi, processes, tasks) = (
            self.log_threads.flag()?,
            self.log_multiprocessing.flag()?,
            self.log_processes.flag()?,
            self.log_asyncio_tasks.flag()?,
        );
        let Some(Object::Int(start)) = self.start_time.get() else {
            return None;
        };
        let Some(Object::Dict(levels)) = self.level_to_name.get() else {
            return None;
        };
        let level_name = match levels.try_borrow().ok()?.get(&LeafProbe::new(level)?) {
            Some(s @ Object::Str(s2)) if !s2.is_empty() => s.clone(),
            _ => return None,
        };
        let (file, module) = self.file_and_module(path_s);
        let (thread, thread_name) = if threads {
            let ident = Object::Int(crate::vm_singletons::current_worker_thread_id() as i64);
            (ident.clone(), self.thread_name_of(&ident)?)
        } else {
            (Object::None, Object::None)
        };
        let modules = if multi || tasks {
            match self.modules.get()? {
                Object::Dict(d) => Some(d),
                _ => return None,
            }
        } else {
            None
        };
        let process_name = if multi {
            match get(modules.as_ref()?, "multiprocessing") {
                None | Some(Object::None) => self.main_process.clone(),
                Some(mp) => process_name(&mp, modules.as_ref()?)?,
            }
        } else {
            Object::None
        };
        let task_name = if tasks {
            match get(modules.as_ref()?, "asyncio") {
                None | Some(Object::None) => Object::None,
                Some(Object::Module(m)) => {
                    if !matches!(get(&m.dict, "current_task"), Some(Object::Builtin(b)) if b.name == "current_task")
                    {
                        return None;
                    }
                    crate::stdlib::asyncio_mod::running_task_name()?
                }
                Some(_) => return None,
            }
        } else {
            Object::None
        };
        let process = if processes {
            Object::Int(i64::from(std::process::id()))
        } else {
            Object::None
        };
        let ct = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_nanos(),
        )
        .ok()?;
        let created = ct as f64 / 1e9;
        let mut msecs = ((ct % 1_000_000_000) / 1_000_000) as f64;
        // (Rounding up to the next second: see the Python body.)
        if msecs == 999.0 && created as i64 != ct / 1_000_000_000 {
            msecs = 0.0;
        }
        let values = [
            name.clone(),
            msg.clone(),
            args,
            level_name,
            level.clone(),
            path.clone(),
            file,
            module,
            exc_info.clone(),
            Object::None,
            sinfo.clone(),
            lineno.clone(),
            func.clone(),
            Object::Float(created),
            Object::Float(msecs),
            Object::Float((ct - start) as f64 / 1e6),
            thread,
            thread_name,
            process_name,
            process,
            task_name,
        ];
        self.put(rec, values);
        Some(())
    }

    /// Store [`FIELDS`]' values: into a new record of a class whose names
    /// begin with them in one step, into any other one by one.
    fn put(&self, rec: &PyInstance, values: [Object; 21]) {
        let cls = rec.cls_raw();
        let mut values = values.map(Some);
        let filled = !rec.c_body.is_struct()
            && !crate::gil::free_threading_enabled()
            && cls
                .shared_keys
                .get()
                .filter(|keys| self.keys_in_order(cls, keys))
                .is_some_and(|keys| {
                    if rec.deferred.get() && !values.iter().flatten().all(Object::is_gc_atomic) {
                        rec.ensure_gc_tracked();
                    }
                    // SAFETY: a store with nothing else running; the view
                    // ends with the fill.
                    unsafe { rec.dict.split_peek_mut() }.is_some_and(|split| {
                        split.reserve_for(|| cls.shared_keys.share(), keys.len());
                        split.fill_fresh(
                            keys,
                            || cls.shared_keys.share(),
                            FIELDS.len(),
                            |k| values[k].take().unwrap_or(Object::None),
                        )
                    })
                });
        if !filled {
            for (name, value) in self.fields.iter().zip(values) {
                store(rec, name, value.unwrap_or(Object::None));
            }
        }
    }

    /// Whether `keys`, the names `cls`'s instances share, begin with
    /// [`FIELDS`] in order.
    fn keys_in_order(&self, cls: &TypeObject, keys: &SharedKeys) -> bool {
        let ver = cls.attr_version.peek();
        let at = std::ptr::from_ref(keys) as usize;
        if ver == self.in_order.0.load(Ordering::Relaxed)
            && at == self.in_order.1.load(Ordering::Relaxed)
        {
            return true;
        }
        let same = self.fields.iter().enumerate().all(|(i, name)| {
            keys.get(i)
                .is_some_and(|k| matches!(&k.0, Object::Str(s) if **s == **name))
        });
        if same {
            self.in_order.0.store(ver.quiet(), Ordering::Relaxed);
            self.in_order.1.store(at, Ordering::Relaxed);
        }
        same
    }

    /// The keys of `template`, the last one's remembered.
    fn keys_of(&self, template: &SharedStr) -> Rc<Vec<Attr>> {
        let mut last = self.last_template.lock();
        if let Some((t, keys)) = last.as_ref() {
            if SharedStr::ptr_eq(t, template) {
                return keys.clone();
            }
        }
        let keys: Vec<Attr> = template
            .split("%(")
            .skip(1)
            .filter_map(|rest| rest.split_once(')'))
            .map(|(key, _)| Attr::new(key))
            .collect();
        let keys = Rc::new(keys);
        *last = Some((template.clone(), keys.clone()));
        keys
    }

    /// Whether `rec.name = value` is a plain store for each of [`FIELDS`]:
    /// the default `__setattr__`, a dict to store into, and no descriptor
    /// of the name on the class.
    fn plain_stores(&self, rec: &PyInstance) -> bool {
        let cls = rec.cls_raw();
        let ver = cls.attr_version.peek();
        if ver == 0 {
            return false;
        }
        if ver == self.stores.load(Ordering::Relaxed) {
            return true;
        }
        let plain = cls.native_kind.get() == 0
            && cls.c_ext_ptr.get() == 0
            && rec.native.get().is_none()
            && cls.has_managed_dict()
            && cls.setattr_is_default()
            && FIELDS.iter().all(|n| cls.lookup(n).is_none())
            && cls.lookup("message").is_none()
            && cls.lookup("asctime").is_none();
        if plain {
            self.stores.store(ver.quiet(), Ordering::Relaxed);
        }
        plain
    }

    /// `os.path.basename(path)` and that name without its extension
    /// (`os.path.splitext(name)[0]`), the last path's remembered.
    fn file_and_module(&self, path: &SharedStr) -> (Object, Object) {
        let mut last = self.last_path.lock();
        if let Some((p, file, module)) = last.as_ref() {
            if SharedStr::ptr_eq(p, path) {
                return (file.clone(), module.clone());
            }
        }
        let name = path.rsplit('/').next().unwrap_or("");
        // (A name's leading dots begin no extension.)
        let stem = match name.rfind('.') {
            Some(dot) if name[..dot].bytes().any(|b| b != b'.') => &name[..dot],
            _ => name,
        };
        let (file, module) = (Object::from_str(name), Object::from_str(stem));
        *last = Some((path.clone(), file.clone(), module.clone()));
        (file, module)
    }

    /// `threading.current_thread().name` of the thread `ident`.
    fn thread_name_of(&self, ident: &Object) -> Option<Object> {
        let Some(Object::Dict(active)) = self.active.get() else {
            return None;
        };
        let thread = active
            .try_borrow()
            .ok()?
            .get(&LeafProbe::new(ident)?)
            .cloned();
        let Some(Object::Instance(t)) = thread else {
            return None;
        };
        let cls = t.cls_raw();
        let ver = cls.attr_version.peek();
        if ver == 0 {
            return None;
        }
        if ver != self.thread.load(Ordering::Relaxed) {
            if !crate::Interpreter::default_getattribute(cls)
                || !cls
                    .lookup("name")
                    .is_some_and(|p| p.is_same(&self.thread_name))
            {
                return None;
            }
            self.thread.store(ver.quiet(), Ordering::Relaxed);
        }
        self.reads.thread_name.of(&t)
    }

    /// `_format_record(formatter, record)`: `Formatter.format`'s text, the
    /// record's `message` (and `asctime`) stored, or `None`.
    fn format(&self, a: &[Object]) -> Option<Object> {
        let [Object::Instance(fmt), Object::Instance(rec)] = a else {
            return None;
        };
        if crate::trace::any_observers_active()
            || crate::object::exotic_str_keys_possible()
            || !stock_class(fmt, &self.formatter)
            || !stock_class(rec, &self.record)
            || !self.plain_stores(rec)
        {
            return None;
        }
        // The formatter's own attributes are the three its `__init__`
        // stores, and perhaps a `converter`: no method is shadowed.
        let reads = &self.reads;
        let converter = reads.converter.of(fmt);
        if fmt.attr_count() != 3 + usize::from(converter.is_some()) || reads.fmt.of(fmt).is_none() {
            return None;
        }
        let (Some(Object::Instance(style)), Some(datefmt)) =
            (reads.style.of(fmt), reads.datefmt.of(fmt))
        else {
            return None;
        };
        if !std::ptr::eq(style.cls_raw(), Rc::as_ptr(&self.percent_style))
            || !stock_class(&style, &self.style)
            || style.attr_count() != 2
            || !matches!(reads.defaults.of(&style), Some(Object::None))
        {
            return None;
        }
        let Some(Object::Str(template)) = reads.style_fmt.of(&style) else {
            return None;
        };
        // Nothing to append.
        for name in [&reads.exc_info, &reads.exc_text, &reads.stack_info] {
            if !matches!(name.of(rec)?, Object::None | Object::Bool(false)) {
                return None;
            }
        }
        // `record.getMessage()`.
        let Some(msg @ Object::Str(_)) = reads.msg.of(rec) else {
            return None;
        };
        let message = match reads.args.of(rec)? {
            Object::None => msg,
            Object::Tuple(t) if t.is_empty() => msg,
            args @ (Object::Tuple(_) | Object::Dict(_)) => {
                let Object::Str(m) = &msg else {
                    return None;
                };
                Object::from_str(crate::percent_render_plain_value(m, &args)?)
            }
            _ => return None,
        };
        let asctime = if template.contains("%(asctime)") {
            Some(self.asctime_of(fmt, rec, converter, &datefmt)?)
        } else {
            None
        };
        store(rec, &self.message, message);
        if let Some(text) = asctime {
            store(rec, &self.asctime, Object::from_str(text));
        }
        let keys = self.keys_of(&template);
        let mut next = keys.iter();
        // (A key the scan split otherwise is looked up by itself.)
        crate::percent_render_attrs(&template, &mut |key| match next.next() {
            Some(a) if *a.name == *key => a.of(rec),
            _ => rec.attr_get_str(key),
        })
        .map(Object::from_str)
    }

    /// `formatter.formatTime(record, None)` with the class's own formats
    /// and `time.localtime` or `time.gmtime`.
    fn asctime_of(
        &self,
        fmt: &PyInstance,
        rec: &PyInstance,
        converter: Option<Object>,
        datefmt: &Object,
    ) -> Option<String> {
        if !matches!(datefmt, Object::None) || !self.stock_helpers() {
            return None;
        }
        let cls = fmt.cls_raw();
        let is = |name: &str, want: &str| matches!(cls.lookup(name), Some(Object::Str(s)) if &*s == want);
        if !is("default_time_format", "%Y-%m-%d %H:%M:%S") || !is("default_msec_format", "%s,%03d")
        {
            return None;
        }
        let converter = converter.or_else(|| cls.lookup("converter"))?;
        let utc = if converter.is_same(&self.localtime) {
            false
        } else if converter.is_same(&self.gmtime) {
            true
        } else {
            return None;
        };
        let (Some(Object::Float(created)), Some(Object::Float(msecs))) =
            (self.reads.created.of(rec), self.reads.msecs.of(rec))
        else {
            return None;
        };
        if !(0.0..1e11).contains(&created) || !(0.0..1000.0).contains(&msecs) {
            return None;
        }
        let [y, mo, d, h, mi, s] = crate::stdlib::time::civil_fields(created.floor() as i64, utc)?;
        if !(1000..=9999).contains(&y) {
            return None;
        }
        let mut out = String::with_capacity(23);
        let mut put = |v: i64, width: u32, end: char| {
            for p in (0..width).rev() {
                out.push(char::from(b'0' + (v / 10_i64.pow(p) % 10) as u8));
            }
            if end != '\0' {
                out.push(end);
            }
        };
        put(y, 4, '-');
        put(mo, 2, '-');
        put(d, 2, ' ');
        put(h, 2, ':');
        put(mi, 2, ':');
        put(s, 2, ',');
        put(msecs as i64, 3, '\0');
        Some(out)
    }
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("State").finish_non_exhaustive()
    }
}

/// Whether the class of `inst` answers each name with the function it did
/// in the class it was taken from, under the default attribute access.
fn stock_class<const N: usize>(
    inst: &PyInstance,
    (methods, seen): &([(&'static str, Object); N], AtomicU64),
) -> bool {
    let cls = inst.cls_raw();
    let ver = cls.attr_version.peek();
    if ver == 0 || inst.native.get().is_some() {
        return false;
    }
    if ver == seen.load(Ordering::Relaxed) {
        return true;
    }
    let stock = cls.native_kind.get() == 0
        && cls.c_ext_ptr.get() == 0
        && crate::Interpreter::default_getattribute(cls)
        && methods
            .iter()
            .all(|(name, f)| cls.lookup(name).is_some_and(|g| g.is_same(f)));
    if stock {
        seen.store(ver.quiet(), Ordering::Relaxed);
    }
    stock
}

/// `mp.current_process().name`, `mp` the imported `multiprocessing`.
fn process_name(mp: &Object, modules: &Dict) -> Option<Object> {
    let Object::Module(mp) = mp else {
        return None;
    };
    let Some(Object::Module(process)) = get(modules, "multiprocessing.process") else {
        return None;
    };
    if !get(&mp.dict, "current_process")?.is_same(&get(&process.dict, "current_process")?) {
        return None;
    }
    let (Some(Object::Instance(p)), Some(Object::Type(base))) = (
        get(&process.dict, "_current_process"),
        get(&process.dict, "BaseProcess"),
    ) else {
        return None;
    };
    if !crate::Interpreter::default_getattribute(p.cls_raw())
        || !p.cls_raw().lookup("name")?.is_same(&base.lookup("name")?)
    {
        return None;
    }
    p.attr_get_str("_name")
}

/// `inst.name = value`, a plain store (see [`State::plain_stores`]).
fn store(inst: &PyInstance, name: &SharedStr, value: Object) {
    let old = match inst.split_store(name, value) {
        Ok(old) => old,
        Err(value) => inst
            .dict_cell()
            .borrow_mut()
            .insert(crate::object::DictKey(Object::Str(name.clone())), value),
    };
    drop(old);
}
