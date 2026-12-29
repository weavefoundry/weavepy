//! `_weave_lsprof`: the accounting of `_lsprof.Profiler`, `cProfile`'s core
//! (CPython's `Modules/_lsprof.c`), while it keeps time by itself.
//!
//! The Python class in `python/_lsprof.py` registers the profiler as a
//! `sys.monitoring` tool, as CPython's does, and keeps the accounting for a
//! timer of the caller's. Otherwise the events that the interpreter would
//! hand to the tool's callbacks come here instead: a call entered, or left,
//! by its code object or its C function, with no arguments built.

use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use crate::error::{type_error, RuntimeError};
use crate::import::ModuleCache;
use crate::object::{BuiltinFn, DictData, DictKey, Object, PyModule};
use crate::sync::Rc;
use crate::sync::RefCell;
use crate::Interpreter;

/// The `sys.monitoring` tool that profilers register as.
pub(crate) const TOOL: usize = 2;

/// What tells one profiled callable from another: the address of its code
/// object, or of its C function and the class it's bound to an instance of.
type Key = (usize, usize);

/// CPython's `ProfilerEntry`.
struct Entry {
    /// The code object, or the text that stands for a C function.
    code: Object,
    calls: u64,
    recursive: u64,
    level: u64,
    total: i64,
    inline: i64,
    callees: Vec<Callee>,
}

/// CPython's `ProfilerSubEntry`.
struct Callee {
    entry: u32,
    calls: u64,
    recursive: u64,
    level: u64,
    total: i64,
    inline: i64,
}

/// CPython's `ProfilerContext`: a call that runs.
struct Running {
    key: Key,
    entry: u32,
    since: i64,
    below: i64,
}

#[derive(Default)]
struct State {
    entries: Vec<Entry>,
    known: std::collections::HashMap<Key, u32, crate::monitor::BuildHash>,
    named: std::collections::HashMap<String, u32>,
    /// What the keys' addresses belong to.
    held: Vec<Object>,
    /// The calls that run, by thread.
    threads: Vec<(usize, Vec<Running>)>,
    subcalls: bool,
    builtins: bool,
}

/// C functions made anew for each use would fill the tables of keys: past
/// this many they start over (the entries stay, by name).
const MOST_HELD: usize = 1 << 14;

type Core = Arc<Mutex<State>>;

/// The profiler that counts.
static ACTIVE: Mutex<Option<Core>> = Mutex::new(None);

/// [`ACTIVE`]'s, for the events to find (null if there is none).
static COUNTING: AtomicPtr<Mutex<State>> = AtomicPtr::new(std::ptr::null_mut());

/// Whether there is one.
static ON: AtomicBool = AtomicBool::new(false);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether the profiler's events come here.
#[inline]
pub(crate) fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

fn now() -> i64 {
    static ORIGIN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    ORIGIN.get_or_init(Instant::now).elapsed().as_nanos() as i64
}

fn thread() -> usize {
    thread_local! {
        static HERE: u8 = const { 0 };
    }
    HERE.with(|h| std::ptr::from_ref(h) as usize)
}

impl State {
    fn running(&mut self) -> &mut Vec<Running> {
        let me = thread();
        let at = match self.threads.iter().position(|(t, _)| *t == me) {
            Some(at) => at,
            None => {
                self.threads.push((me, Vec::new()));
                self.threads.len() - 1
            }
        };
        &mut self.threads[at].1
    }

    fn add(&mut self, code: Object) -> u32 {
        self.entries.push(Entry {
            code,
            calls: 0,
            recursive: 0,
            level: 0,
            total: 0,
            inline: 0,
            callees: Vec::new(),
        });
        self.entries.len() as u32 - 1
    }

    /// CPython's `initContext`.
    fn enter(&mut self, key: Key, entry: u32) {
        self.entries[entry as usize].level += 1;
        if self.subcalls {
            if let Some(caller) = self.running().last().map(|c| c.entry) {
                let callees = &mut self.entries[caller as usize].callees;
                let callee = match callees.iter_mut().position(|c| c.entry == entry) {
                    Some(at) => &mut callees[at],
                    None => {
                        callees.push(Callee {
                            entry,
                            calls: 0,
                            recursive: 0,
                            level: 0,
                            total: 0,
                            inline: 0,
                        });
                        callees.last_mut().expect("just pushed")
                    }
                };
                callee.level += 1;
            }
        }
        self.running().push(Running {
            key,
            entry,
            since: now(),
            below: 0,
        });
    }

    /// The call of `key` that runs innermost is over (and what it called).
    fn leave(&mut self, key: Key) {
        let now = now();
        let running = self.running();
        let Some(at) = running.iter().rposition(|c| c.key == key) else {
            // It began before the profiler did.
            return;
        };
        for _ in at..running.len() {
            self.stop(now);
        }
    }

    /// CPython's `Stop`, of the innermost call.
    fn stop(&mut self, now: i64) {
        let subcalls = self.subcalls;
        let running = self.running();
        let Some(done) = running.pop() else {
            return;
        };
        let total = now - done.since;
        let inline = total - done.below;
        let caller = running.last_mut().map(|c| {
            c.below += total;
            c.entry
        });
        let entry = &mut self.entries[done.entry as usize];
        entry.level -= 1;
        if entry.level == 0 {
            entry.total += total;
        } else {
            entry.recursive += 1;
        }
        entry.inline += inline;
        entry.calls += 1;
        if !subcalls {
            return;
        }
        if let Some(caller) = caller {
            let callees = &mut self.entries[caller as usize].callees;
            if let Some(c) = callees.iter_mut().find(|c| c.entry == done.entry) {
                c.level = c.level.saturating_sub(1);
                if c.level == 0 {
                    c.total += total;
                } else {
                    c.recursive += 1;
                }
                c.inline += inline;
                c.calls += 1;
            }
        }
    }

    /// The innermost call, of `key`, hadn't begun after all.
    fn retract(&mut self, key: Key) {
        let running = self.running();
        if running.last().is_none_or(|c| c.key != key) {
            return;
        }
        let Some(gone) = running.pop() else {
            return;
        };
        let caller = running.last().map(|c| c.entry);
        self.entries[gone.entry as usize].level -= 1;
        if let (true, Some(caller)) = (self.subcalls, caller) {
            let callees = &mut self.entries[caller as usize].callees;
            if let Some(c) = callees.iter_mut().find(|c| c.entry == gone.entry) {
                c.level = c.level.saturating_sub(1);
            }
        }
    }

    /// End every call that runs (CPython's `flush_unmatched`).
    fn stop_all(&mut self) {
        let now = now();
        let mut threads = std::mem::take(&mut self.threads);
        let me = thread();
        for (_, running) in &mut threads {
            self.threads.push((me, std::mem::take(running)));
            while !self.running().is_empty() {
                self.stop(now);
            }
            self.threads.clear();
        }
    }
}

/// `f` on the profiler that counts.
fn active(f: impl FnOnce(&mut State)) {
    let core = COUNTING.load(Ordering::Acquire);
    if !core.is_null() {
        // SAFETY: `ACTIVE` holds what this points at; events come, and
        // `switch` runs, with the GIL held (see `trace::profiler_alone`).
        f(&mut lock(unsafe { &*core }));
    }
}

/// A Python function of `code` starts or goes on.
pub(crate) fn enter(code: &Rc<weavepy_compiler::CodeObject>) {
    let key = (Rc::as_ptr(code) as usize, 0);
    active(|s| {
        let entry = match s.known.get(&key) {
            Some(&e) => e,
            None => {
                let e = s.add(Object::Code(code.clone()));
                s.known.insert(key, e);
                e
            }
        };
        s.enter(key, entry);
    });
}

/// One returns, yields, or is left by an exception.
pub(crate) fn leave(code: &Rc<weavepy_compiler::CodeObject>) {
    let key = (Rc::as_ptr(code) as usize, 0);
    active(|s| s.leave(key));
}

/// The C function that a call instruction's `callable` stands for, if it's
/// one that profilers count, and the object it's bound to (CPython's
/// `get_cfunc_from_callable`): built-in functions and methods, not classes
/// or the wrappers of slots.
fn counted<'a>(
    callable: &'a Object,
    first: Option<&'a Object>,
) -> Option<(&'a Rc<BuiltinFn>, Option<&'a Object>)> {
    match callable {
        Object::Builtin(b) if b.name == "super" => None,
        Object::Builtin(b) => match crate::descr_registry::descr_type(callable) {
            // (A method and the object it was read from, as loads leave them.)
            None => match first {
                Some(f) if b.binds_instance => {
                    let name = b.name.trim_start_matches('.');
                    (!crate::builtins::is_slot_method(f, name)).then_some((b, Some(f)))
                }
                // (A generator's, with the generator.)
                Some(f)
                    if is_generator(f)
                        && matches!(
                            crate::builtin_display_name(b.name),
                            "send" | "throw" | "close" | "asend" | "athrow" | "aclose"
                        ) =>
                {
                    Some((b, Some(f)))
                }
                _ => Some((b, None)),
            },
            Some(t) if t.name == "method_descriptor" => first.map(|f| (b, Some(f))),
            Some(_) => None,
        },
        Object::BoundMethod(bm) => match &bm.function {
            // (A generator's method, which its loads always bind.)
            Object::Builtin(b) if is_generator(&bm.receiver) => Some((b, Some(&bm.receiver))),
            Object::Builtin(b) if bm.is_pymethod_type() => {
                crate::descr_registry::descr_type(&bm.function)
                    .is_none()
                    .then_some((b, None))
            }
            Object::Builtin(b) => {
                let bt = crate::builtin_types::builtin_types();
                Rc::ptr_eq(&crate::builtins::class_of(callable), &bt.builtin_function_)
                    .then_some((b, Some(&bm.receiver)))
            }
            _ => None,
        },
        _ => None,
    }
}

fn is_generator(o: &Object) -> bool {
    matches!(
        o,
        Object::Generator(_) | Object::Coroutine(_) | Object::AsyncGenerator(_)
    )
}

/// Whether a call of `callable` is a C function's, as far as profilers go.
pub(crate) fn counts(callable: &Object) -> bool {
    !matches!(callable, Object::Function(_) | Object::Type(_))
        && !matches!(callable, Object::BoundMethod(bm) if matches!(bm.function, Object::Function(_)))
}

fn key_of(f: &Rc<BuiltinFn>, bound: Option<&Object>) -> Key {
    let class = bound.map_or(0, |b| match b {
        Object::Type(t) => Rc::as_ptr(t) as usize,
        b => Rc::as_ptr(&crate::builtins::class_of(b)) as usize,
    });
    (Rc::as_ptr(f) as usize, class)
}

/// A call instruction calls `callable`, with `first` its first argument.
pub(crate) fn enter_native(interp: &mut Interpreter, callable: &Object, first: Option<&Object>) {
    let Some((f, bound)) = counted(callable, first) else {
        return;
    };
    let key = key_of(f, bound);
    let mut seen = false;
    let mut wanted = true;
    active(|s| {
        wanted = s.builtins;
        if let (true, Some(&e)) = (s.builtins, s.known.get(&key)) {
            seen = true;
            s.enter(key, e);
        }
    });
    if seen || !wanted {
        return;
    }
    let name = describe(interp, f, bound);
    let mut old = Vec::new();
    active(|s| {
        let entry = match s.named.get(&name) {
            Some(&e) => e,
            None => {
                let e = s.add(Object::from_str(name.as_str()));
                s.named.insert(name, e);
                e
            }
        };
        if s.held.len() >= MOST_HELD {
            let entries = &s.entries;
            s.known
                .retain(|_, e| matches!(entries[*e as usize].code, Object::Code(_)));
            old = std::mem::take(&mut s.held);
        }
        s.known.insert(key, entry);
        s.held.push(Object::Builtin(f.clone()));
        match bound {
            Some(Object::Type(t)) => s.held.push(Object::Type(t.clone())),
            Some(b) => s.held.push(Object::Type(crate::builtins::class_of(b))),
            None => {}
        }
        s.enter(key, entry);
    });
}

/// What [`begin_native`] made of a call.
pub(crate) enum Begun {
    /// Profilers don't count it.
    Uncounted,
    /// It's counted, but this is its function's first call, which
    /// [`enter_native`] begins.
    First,
    /// Begun: [`end_native`] or [`retract_native`] takes the key.
    Running((usize, usize)),
}

/// As [`enter_native`], for a call that compiled code makes.
pub(crate) fn begin_native(callable: &Object, first: Option<&Object>) -> Begun {
    let Some((f, bound)) = counted(callable, first) else {
        return Begun::Uncounted;
    };
    let key = key_of(f, bound);
    let mut begun = Begun::Uncounted;
    active(|s| {
        if s.builtins {
            begun = match s.known.get(&key) {
                Some(&e) => {
                    s.enter(key, e);
                    Begun::Running(key)
                }
                None => Begun::First,
            };
        }
    });
    begun
}

/// The call that [`begin_native`] gave `key` for has returned or raised.
pub(crate) fn end_native(key: (usize, usize)) {
    active(|s| s.leave(key));
}

/// That call wasn't made: another path makes it, and begins it again.
pub(crate) fn retract_native(key: (usize, usize)) {
    active(|s| s.retract(key));
}

/// That call has returned or raised.
pub(crate) fn leave_native(callable: &Object, first: Option<&Object>) {
    if let Some((f, bound)) = counted(callable, first) {
        let key = key_of(f, bound);
        active(|s| s.leave(key));
    }
}

/// `t`'s name as CPython's types carry it: with its module, unless that's
/// `builtins`.
fn type_name(interp: &mut Interpreter, t: &Rc<crate::types::TypeObject>) -> String {
    let t = Object::Type(t.clone());
    let mut read = |name| match interp.load_attr_public(&t, name) {
        Ok(Object::Str(s)) => Some(s.to_string()),
        _ => None,
    };
    let name = read("__qualname__").unwrap_or_default();
    match read("__module__") {
        Some(m) if m != "builtins" => format!("{m}.{name}"),
        _ => name,
    }
}

/// CPython's `normalizeUserObj`: the text that stands for a C function.
fn describe(interp: &mut Interpreter, f: &Rc<BuiltinFn>, bound: Option<&Object>) -> String {
    let func = Object::Builtin(f.clone());
    let mut read = |of: &Object, name| match interp.load_attr_public(of, name) {
        Ok(Object::Str(s)) => Some(s.to_string()),
        _ => None,
    };
    let name = read(&func, "__name__").unwrap_or_else(|| f.name.trim_start_matches('.').to_owned());
    match bound {
        Some(Object::Type(t)) => {
            let of = type_name(interp, t);
            format!("<built-in method {of}.{name}>")
        }
        Some(Object::Module(m)) => format!("<built-in method {}.{name}>", m.name),
        Some(b) => {
            let class = crate::builtins::class_of(b);
            let owner = class.lookup_with_owner(&name).map_or(class, |(_, o)| o);
            let of = type_name(interp, &owner);
            format!("<method '{name}' of '{of}' objects>")
        }
        None => match read(&func, "__module__") {
            Some(m) => format!("<built-in method {m}.{name}>"),
            None => format!("<built-in method {name}>"),
        },
    }
}

/// The profiler that counts, on (`begin`) or off.
fn switch(core: Option<&Core>) {
    let at = core.map_or(std::ptr::null_mut(), |c| Arc::as_ptr(c).cast_mut());
    COUNTING.store(at, Ordering::Release);
    let old = std::mem::replace(&mut *lock(&ACTIVE), core.cloned());
    ON.store(core.is_some(), Ordering::Release);
    drop(old);
}

fn seconds(ns: i64) -> Object {
    Object::Float(ns as f64 * 1e-9)
}

/// `getstats()`'s rows, as plain tuples: `(code, callcount, reccallcount,
/// totaltime, inlinetime, calls)`, `calls` a list of the like or `None`.
fn stats(s: &State) -> Object {
    let count = |n: u64| Object::Int(n as i64);
    let rows = s
        .entries
        .iter()
        .filter(|e| e.calls != 0)
        .map(|e| {
            let calls: Vec<Object> = e
                .callees
                .iter()
                .filter(|c| c.calls != 0)
                .map(|c| {
                    Object::new_tuple(vec![
                        s.entries[c.entry as usize].code.clone(),
                        count(c.calls),
                        count(c.recursive),
                        seconds(c.total),
                        seconds(c.inline),
                    ])
                })
                .collect();
            Object::new_tuple(vec![
                e.code.clone(),
                count(e.calls),
                count(e.recursive),
                seconds(e.total),
                seconds(e.inline),
                if calls.is_empty() {
                    Object::None
                } else {
                    Object::new_list(calls)
                },
            ])
        })
        .collect();
    Object::new_list(rows)
}

/// `core(what, ...)` for one profiler: 0 begins with `subcalls` and
/// `builtins`, 1 ends (the call of `disable` that it is counts), 2 gives the
/// statistics, 3 clears them.
fn operate(core: &Core, args: &[Object]) -> Result<Object, RuntimeError> {
    let flag = |at: usize| args.get(at).is_some_and(Object::is_truthy);
    match args.first() {
        Some(Object::Int(0)) => {
            {
                let mut s = lock(core);
                s.subcalls = flag(1);
                s.builtins = flag(2);
            }
            switch(Some(core));
        }
        Some(Object::Int(1)) => {
            switch(None);
            const NAME: &str = "<method 'disable' of '_lsprof.Profiler' objects>";
            let mut s = lock(core);
            if s.builtins {
                let entry = match s.named.get(NAME) {
                    Some(&e) => e,
                    None => {
                        let e = s.add(Object::from_static(NAME));
                        s.named.insert(NAME.to_owned(), e);
                        e
                    }
                };
                s.enter((0, 0), entry);
            }
            s.stop_all();
        }
        Some(Object::Int(2)) => return Ok(stats(&lock(core))),
        Some(Object::Int(3)) => {
            let old = {
                let mut s = lock(core);
                let fresh = State {
                    subcalls: s.subcalls,
                    builtins: s.builtins,
                    ..State::default()
                };
                std::mem::replace(&mut *s, fresh)
            };
            drop(old);
        }
        _ => return Err(type_error("unknown operation")),
    }
    Ok(Object::None)
}

/// `new()`: a profiler's accounting (see [`operate`]).
fn new(_args: &[Object]) -> Result<Object, RuntimeError> {
    let core: Core = Arc::default();
    Ok(Object::Builtin(Rc::new(BuiltinFn {
        name: "core",
        binds_instance: false,
        call: Box::new(move |args: &[Object]| operate(&core, args)),
        call_kw: None,
    })))
}

/// `describe(callable, first)`: the text that stands for the C function a
/// call instruction calls, or `None` if profilers don't count it.
fn describe_call(args: &[Object]) -> Result<Object, RuntimeError> {
    let Some(callable) = args.first() else {
        return Err(type_error("describe() takes a callable"));
    };
    let (_, missing) = crate::trace::monitoring_sentinels();
    let first = args.get(1).filter(|f| !f.is_same(&missing));
    let Some((f, bound)) = counted(callable, first) else {
        return Ok(Object::None);
    };
    let interp = crate::builtins::reentrant_interp()?;
    Ok(Object::from_str(describe(interp, f, bound)))
}

pub fn build(_cache: &ModuleCache) -> Rc<PyModule> {
    let dict = Rc::new(RefCell::new(DictData::default()));
    {
        let mut d = dict.borrow_mut();
        for (name, body) in [
            ("new", new as fn(&[Object]) -> Result<Object, RuntimeError>),
            ("describe", describe_call),
        ] {
            d.insert(
                DictKey(Object::from_static(name)),
                Object::Builtin(Rc::new(BuiltinFn {
                    name,
                    binds_instance: false,
                    call: Box::new(body),
                    call_kw: None,
                })),
            );
        }
    }
    Rc::new(PyModule {
        name: "_weave_lsprof".to_owned(),
        filename: None,
        dict,
    })
}
