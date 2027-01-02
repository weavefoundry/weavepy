//! The pickler for what the speculative encoder declines: objects whose
//! reduction runs Python code (`__reduce_ex__`, `__getstate__`, a
//! `dispatch_table` entry), functions and classes by name, sets, and
//! cycles, at every protocol.
//!
//! This follows `Modules/_pickle.c`: one recursive `save` that writes as it
//! goes and calls the interpreter where the C pickler calls Python. Once it
//! has run any code it can't hand the object back, so it raises what the
//! pickler would, with the same notes.

use super::{classes, extend, identity, ClassPlan, Encoded, Encoder, Framer, Kept};
use crate::builtin_types::builtin_types;
use crate::error::{type_error, PyException, RuntimeError};
use crate::fasthash::FxHashMap;
use crate::object::{DictData, Object, StrKey};
use crate::sync::{Rc, RefCell};
use crate::types::{PyInstance, TypeObject};
use crate::Interpreter;

const BATCH: usize = 1000;

type Done = Result<(), RuntimeError>;

fn raised(name: &str, message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::new(crate::builtin_types::make_exception(
        name, message,
    )))
}

/// The encoder declines a write only when it can't reserve memory for it.
fn written<T>(done: Option<T>) -> Result<T, RuntimeError> {
    done.ok_or_else(|| raised("MemoryError", ""))
}

/// `done`, with `note` added to an exception, as `_PyErr_FormatNote` does.
#[inline]
fn noted<T>(
    done: Result<T, RuntimeError>,
    note: impl FnOnce() -> String,
) -> Result<T, RuntimeError> {
    if let Err(RuntimeError::PyException(exc)) = &done {
        exc.add_note(note());
    }
    done
}

/// `type(value)` as `%T` writes it: with its module, but for a built-in's
/// or `__main__`'s.
fn type_label(value: &Object) -> String {
    class_label(&crate::builtins::class_of(value))
}

fn class_label(class: &Rc<TypeObject>) -> String {
    let (module, name) = {
        let dict = class.dict.borrow();
        let name = match dict.get(&StrKey("__qualname__")) {
            Some(Object::Str(name)) => name.to_string(),
            _ => class
                .qualname
                .borrow()
                .as_deref()
                .unwrap_or(&class.name)
                .to_owned(),
        };
        let module = match dict.get(&StrKey("__module__")) {
            Some(Object::Str(module)) => Some(module.to_string()),
            _ => None,
        };
        (module, name)
    };
    match module {
        Some(module) if module != "builtins" && module != "__main__" => format!("{module}.{name}"),
        _ => name,
    }
}

/// `getattr(value, name, <none>)`.
fn attribute(
    interp: &mut Interpreter,
    value: &Object,
    name: &str,
) -> Result<Option<Object>, RuntimeError> {
    match interp.load_attr_public(value, name) {
        Ok(found) => Ok(Some(found)),
        Err(error) if is_attribute_error(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

pub(in crate::stdlib::pickle_accel) fn is_attribute_error(error: &RuntimeError) -> bool {
    let RuntimeError::PyException(exc) = error else {
        return false;
    };
    matches!(&exc.instance, Object::Instance(instance)
        if instance.cls().is_subclass_of(&builtin_types().attribute_error))
}

/// The attribute `name` of the module `pickle`.
fn pickle_attribute(modules: &RefCell<DictData>, name: &str) -> Option<Object> {
    let Object::Module(pickle) = classes::pure_get(&modules.borrow(), "pickle")?? else {
        return None;
    };
    let dict = pickle.dict.borrow();
    classes::pure_get(&dict, name)?
}

/// The exception `pickle.<name>(message)`.
pub(in crate::stdlib::pickle_accel) fn pickle_error(
    modules: &RefCell<DictData>,
    name: &str,
    message: String,
) -> RuntimeError {
    match pickle_attribute(modules, name) {
        Some(Object::Type(class)) => RuntimeError::PyException(PyException::new(
            crate::builtin_types::make_exception_with_class(class, message),
        )),
        _ => raised("ValueError", message),
    }
}

struct General<'a, 'c> {
    enc: Encoder<'c>,
    interp: &'a mut Interpreter,
    modules: Rc<RefCell<DictData>>,
    /// Classes' plans, by address, with the class version each was made at
    /// (`None`: the class's instances reduce the general way).
    plans: FxHashMap<usize, (u64, Option<Rc<ClassPlan>>)>,
    /// `pickle.PickleBuffer`, once looked for.
    buffer_class: Option<Option<Object>>,
}

/// `value`'s protocol-`protocol` pickle, running whatever code its
/// reduction does, and with `export` the values it memoized, as
/// [`super::encode_for`] gives them; `table` is a pickler's own dispatch
/// table, and `prior` its memo so far. `Err` holds what the pickler raises;
/// `None` leaves the pickle to the Python pickler, before any code has run.
pub(in crate::stdlib::pickle_accel) fn encode_general(
    interp: &mut Interpreter,
    value: &Object,
    protocol: u8,
    fix_imports: bool,
    resolved: super::InstanceContext,
    export: bool,
    table: Option<Rc<RefCell<DictData>>>,
    prior: Option<Kept>,
) -> Result<Option<Encoded>, RuntimeError> {
    // (What the protocols for Python 2 write by, when it isn't as made.)
    if protocol < 3
        && (resolved.encode.is_none()
            || resolved.reverse.is_none()
            || (protocol < 2 && resolved.reconstructor.is_none()))
    {
        return Ok(None);
    }
    let legacy = protocol < 4;
    let keeps = prior.is_some();
    let prior = prior.unwrap_or_default();
    let modules = resolved.modules.clone();
    let mut general = General {
        enc: Encoder {
            writer: Framer {
                output: Vec::new(),
                frame_start: legacy.then_some(super::UNFRAMED),
                legacy,
            },
            protocol,
            fix_imports,
            memo: prior.memo,
            // (The code that runs may drop anything already written.)
            pins: (!export).then(Vec::new),
            anonymous: prior.anonymous,
            // (Which pins them too.)
            export: export.then(Vec::new),
            table,
            active: Vec::new(),
            // (Depth is counted where this module recurses.)
            python_headroom: usize::MAX,
            context: &|| None,
            resolved: Some(resolved),
            classes: FxHashMap::default(),
            slot_name_caches: Vec::new(),
            spare_slots: Vec::new(),
        },
        interp,
        modules,
        plans: FxHashMap::default(),
        buffer_class: None,
    };
    if protocol >= 2 {
        written(extend(&mut general.enc.writer.output, &[0x80, protocol]))?;
    }
    general.save(value)?;
    written(general.enc.writer.write(b"."))?;
    general.enc.writer.commit(true);
    general.enc.publish_slot_name_caches();
    let memo = general.enc.export.take().unwrap_or_default();
    let kept = keeps.then(|| Kept {
        memo: std::mem::take(&mut general.enc.memo),
        anonymous: general.enc.anonymous,
    });
    Ok(Some((general.enc.writer.output, memo, kept)))
}

impl General<'_, '_> {
    fn write(&mut self, data: &[u8]) -> Done {
        written(self.enc.writer.write(data))
    }

    fn memoize(&mut self, value: &Object) -> Done {
        written(self.enc.memoize(value, identity(value)))
    }

    fn error(&self, message: String) -> RuntimeError {
        pickle_error(&self.modules, "PicklingError", message)
    }

    /// A value that holds no others, as the speculative encoder writes it.
    #[inline]
    fn save_leaf(&mut self, value: &Object) -> Done {
        if self.enc.protocol < 4 {
            self.leaf_fits(value)?;
            if let (Object::Long(number), true) = (value, self.enc.protocol < 2) {
                if number.bits() > 14_000 {
                    // (Its `repr` raises past the limit on digits.)
                    let digits = self.interp.repr_object(value)?;
                    return self.write(format!("L{digits}L\n").as_bytes());
                }
            }
        }
        written(self.enc.save(value, 0))
    }

    /// Protocols below 4 have no eight-byte lengths.
    fn leaf_fits(&self, value: &Object) -> Done {
        let (kind, length, needed) = match value {
            Object::Str(text) => ("string", text.len(), 4),
            Object::Bytes(data) if self.enc.protocol == 3 => ("bytes object", data.len(), 4),
            _ => return Ok(()),
        };
        if self.enc.protocol == 0 || u32::try_from(length).is_ok() {
            return Ok(());
        }
        Err(raised(
            "OverflowError",
            format!(
                "serializing a {kind} larger than 4 GiB requires pickle protocol {needed} or higher"
            ),
        ))
    }

    fn save(&mut self, value: &Object) -> Done {
        match value {
            Object::None
            | Object::Bool(_)
            | Object::Int(_)
            | Object::Long(_)
            | Object::Float(_)
            | Object::Str(_)
            | Object::Bytes(_) => return self.save_leaf(value),
            _ => {}
        }
        self.enc.writer.commit(false);
        if matches!(value, Object::Tuple(items) if items.is_empty()) {
            return self.write(if self.enc.protocol == 0 { b"(t" } else { b")" });
        }
        if let Some(index) = self.enc.memo.get(identity(value)) {
            return written(self.enc.get(index));
        }
        let _depth = match crate::recursion::enter() {
            crate::recursion::Enter::Ok(guard) => guard,
            crate::recursion::Enter::Overflow => {
                return Err(raised(
                    "RecursionError",
                    "maximum recursion depth exceeded while pickling an object",
                ))
            }
        };
        stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, || self.save_object(value))
    }

    fn save_object(&mut self, value: &Object) -> Done {
        match value {
            Object::List(items) => self.save_list(value, items),
            Object::Dict(items) => {
                self.write(if self.enc.protocol == 0 { b"(d" } else { b"}" })?;
                self.memoize(value)?;
                self.save_dict_items(value, items)
            }
            Object::Set(_) | Object::FrozenSet(_) if self.enc.protocol < 4 => {
                // `set(items)`, with a list of them.
                let (kind, items): (_, Vec<Object>) = match value {
                    Object::FrozenSet(items) => (
                        &builtin_types().frozenset_,
                        items.iter().map(|k| k.0.clone()).collect(),
                    ),
                    Object::Set(items) => (
                        &builtin_types().set_,
                        items.borrow().iter().map(|k| k.0.clone()).collect(),
                    ),
                    _ => unreachable!(),
                };
                let args = Object::new_tuple(vec![Object::new_list(items)]);
                self.save_reduce(&[Object::Type(kind.clone()), args], value)
            }
            Object::Tuple(items) => self.save_tuple(value, items),
            Object::Set(items) => {
                let snapshot: Vec<Object> = items.borrow().iter().map(|k| k.0.clone()).collect();
                self.save_set(value, items, &snapshot)
            }
            Object::FrozenSet(items) => {
                self.write(b"(")?;
                for item in items.iter() {
                    noted(self.save(&item.0), || {
                        format!("when serializing {} element", type_label(value))
                    })?;
                }
                if let Some(index) = self.enc.memo.get(identity(value)) {
                    // (An element led back to the set.)
                    self.write(b"1")?;
                    return written(self.enc.get(index));
                }
                self.write(&[0x91])?;
                self.memoize(value)
            }
            Object::ByteArray(bytes) => {
                if self.enc.protocol >= 5 {
                    return written(self.enc.save(value, 0));
                }
                let kind = Object::Type(builtin_types().bytearray_.clone());
                let data = bytes.borrow().to_vec();
                let args = if data.is_empty() {
                    Vec::new()
                } else {
                    vec![Object::new_bytes(&data)]
                };
                self.save_reduce(&[kind, Object::new_tuple(args)], value)
            }
            Object::WStr(points) if self.enc.protocol == 0 => {
                // (As [`Framer::raw_unicode`], a surrogate escaped.)
                let mut text = String::from("V");
                for &point in points.iter() {
                    match char::from_u32(point) {
                        Some(ch)
                            if point < 256 && !matches!(ch, '\\' | '\0' | '\n' | '\r' | '\x1a') =>
                        {
                            text.push(ch);
                        }
                        _ if point >= 0x1_0000 => text.push_str(&format!("\\U{point:08x}")),
                        _ => text.push_str(&format!("\\u{point:04x}")),
                    }
                }
                text.push('\n');
                let text: Vec<u8> = text.chars().map(|ch| ch as u8).collect();
                self.write(&text)?;
                self.memoize(value)
            }
            Object::WStr(points) => {
                // UTF-8 with the surrogates passed.
                let mut text = Vec::with_capacity(points.len() * 3);
                for &point in points.iter() {
                    match char::from_u32(point) {
                        Some(ch) => text.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes()),
                        None => text.extend_from_slice(&[
                            0xe0 | (point >> 12) as u8,
                            0x80 | (point >> 6 & 0x3f) as u8,
                            0x80 | (point & 0x3f) as u8,
                        ]),
                    }
                }
                written(self.enc.writer.data(&text, true))?;
                self.memoize(value)
            }
            Object::Type(class) => {
                for special in [
                    Object::None,
                    crate::vm_singletons::not_implemented(),
                    crate::vm_singletons::ellipsis(),
                ] {
                    if Rc::ptr_eq(class, &crate::builtins::class_of(&special)) {
                        let kind = Object::Type(builtin_types().type_.clone());
                        return self.save_reduce(&[kind, Object::new_tuple(vec![special])], value);
                    }
                }
                let kind = crate::builtins::class_of(value);
                if !Rc::ptr_eq(&kind, &builtin_types().type_) {
                    // (A metaclass's own reduction, when one is registered.)
                    if let Some(reduce) = self.registered(&kind)? {
                        return self.reduce_with(value, &kind, Some(reduce));
                    }
                }
                self.save_global(value, None)
            }
            Object::Function(_) => self.save_global(value, None),
            Object::Instance(instance) => {
                if self.save_plain(value, instance)? {
                    return Ok(());
                }
                if self.is_buffer(instance) {
                    return self.save_buffer(value);
                }
                self.reduce(value)
            }
            _ => self.reduce(value),
        }
    }

    fn save_tuple(&mut self, value: &Object, items: &[Object]) -> Done {
        let short = items.len() <= 3 && self.enc.protocol >= 2;
        if !short {
            self.write(b"(")?;
        }
        for (index, item) in items.iter().enumerate() {
            noted(self.save(item), || {
                format!("when serializing {} item {index}", type_label(value))
            })?;
        }
        if let Some(index) = self.enc.memo.get(identity(value)) {
            // The items led back to the tuple, which is written already:
            // they go, and it is read back.
            if short {
                self.write(&b"000"[..items.len()])?;
            } else if self.enc.protocol == 0 {
                // (Protocol 0 has no POP_MARK: the mark goes as one more.)
                self.write(&vec![b'0'; items.len() + 1])?;
            } else {
                self.write(b"1")?;
            }
            return written(self.enc.get(index));
        }
        self.write(&[match items.len() {
            _ if !short => b't',
            1 => 0x85,
            2 => 0x86,
            _ => 0x87,
        }])?;
        self.memoize(value)
    }

    /// The item of `items` at `index`: written here when it's a leaf
    /// (`Some(None)`), else cloned out for [`Self::save`]; `None` past the
    /// end.
    #[inline]
    fn list_leaf(
        &mut self,
        items: &RefCell<Vec<Object>>,
        index: usize,
    ) -> Result<Option<Option<Object>>, RuntimeError> {
        let items = items.borrow();
        let Some(item) = items.get(index) else {
            return Ok(None);
        };
        // (Below protocol 4 a leaf may raise, with a note then.)
        if self.enc.protocol >= 4 && written(self.enc.save_leaf(item, 0))? {
            Ok(Some(None))
        } else {
            Ok(Some(Some(item.clone())))
        }
    }

    fn save_list(&mut self, value: &Object, items: &Rc<RefCell<Vec<Object>>>) -> Done {
        // (Protocol 0 has no EMPTY_LIST, and no APPENDS.)
        let text = self.enc.protocol == 0;
        self.write(if text { b"(l" } else { b"]" })?;
        self.memoize(value)?;
        let length = items.borrow().len();
        if length == 0 {
            return Ok(());
        }
        let single = length == 1 || text;
        let mut index = 0;
        // (As `batch_list_exact`, which reads the list as it stands.)
        loop {
            if !single {
                self.write(b"(")?;
            }
            let end = index + if single { 1 } else { BATCH };
            while index < end {
                match self.list_leaf(items, index)? {
                    None => break,
                    Some(None) => {}
                    Some(Some(item)) => noted(self.save(&item), || {
                        format!("when serializing {} item {index}", type_label(value))
                    })?,
                }
                index += 1;
            }
            self.write(if single { b"a" } else { b"e" })?;
            if (single && !text) || index >= items.borrow().len() {
                return Ok(());
            }
        }
    }

    fn save_pair(&mut self, holder: &Object, key: &Object, item: &Object) -> Done {
        self.save(key)?;
        let saved = self.save(item);
        if saved.is_err() {
            let shown = self.interp.repr_object(key)?;
            return noted(saved, || {
                format!("when serializing {} item {shown}", type_label(holder))
            });
        }
        Ok(())
    }

    fn save_dict_items(&mut self, value: &Object, items: &Rc<RefCell<DictData>>) -> Done {
        let length = items.borrow().len();
        if length == 0 {
            return Ok(());
        }
        // (Protocol 0 has no SETITEMS.)
        let text = self.enc.protocol == 0;
        let single = length == 1 || text;
        let mut index = 0;
        loop {
            if text && index >= length {
                return Ok(());
            }
            if !single {
                self.write(b"(")?;
            }
            let mut count = 0;
            while count < BATCH {
                let next = {
                    let items = items.borrow();
                    match items.get_index(index) {
                        None => break,
                        Some((key, item)) => {
                            // (Two leaves are written where they lie.)
                            if self.enc.protocol >= 4
                                && matches!(key.0, Object::Str(_) | Object::Int(_))
                                && matches!(
                                    item,
                                    Object::None
                                        | Object::Bool(_)
                                        | Object::Int(_)
                                        | Object::Float(_)
                                        | Object::Str(_)
                                )
                            {
                                written(self.enc.save(&key.0, 0))?;
                                written(self.enc.save(item, 0))?;
                                None
                            } else {
                                Some((key.0.clone(), item.clone()))
                            }
                        }
                    }
                };
                if let Some((key, item)) = next {
                    self.save_pair(value, &key, &item)?;
                }
                index += 1;
                count += 1;
                if single {
                    break;
                }
            }
            self.write(if single { b"s" } else { b"u" })?;
            if items.borrow().len() != length {
                return Err(raised(
                    "RuntimeError",
                    "dictionary changed size during iteration",
                ));
            }
            if count != BATCH && !text {
                return Ok(());
            }
        }
    }

    fn save_set(
        &mut self,
        value: &Object,
        items: &Rc<RefCell<crate::object::SetData>>,
        snapshot: &[Object],
    ) -> Done {
        self.write(&[0x8f])?;
        self.memoize(value)?;
        if snapshot.is_empty() {
            return Ok(());
        }
        let mut start = 0;
        loop {
            let end = (start + BATCH).min(snapshot.len());
            self.write(b"(")?;
            for item in &snapshot[start..end] {
                noted(self.save(item), || {
                    format!("when serializing {} element", type_label(value))
                })?;
            }
            self.write(&[0x90])?;
            if items.borrow().len() != snapshot.len() {
                return Err(raised("RuntimeError", "set changed size during iteration"));
            }
            if end - start != BATCH {
                return Ok(());
            }
            start = end;
        }
    }

    /// The plan by which an instance of `class` reduces with no Python code
    /// run, as the speculative encoder writes one; made again if the class
    /// changed since.
    fn plan(&mut self, class: &Rc<TypeObject>) -> Option<Rc<ClassPlan>> {
        let key = Rc::as_ptr(class) as usize;
        let version = class.attr_version.get();
        if let Some((seen, plan)) = self.plans.get(&key) {
            if *seen == version && version != 0 {
                return plan.clone();
            }
            self.enc.classes.remove(&key);
        }
        let plan = classes::ambient_state_is_plain()
            .then(|| self.enc.class_plan(class))
            .flatten();
        // (`class` lives while an instance of it is pinned or being saved,
        // and the version is no other class's.)
        self.plans.insert(key, (version, plan.clone()));
        plan
    }

    /// An instance the speculative encoder would take itself, its state
    /// saved by this module: whether it was one.
    fn save_plain(
        &mut self,
        value: &Object,
        instance: &Rc<PyInstance>,
    ) -> Result<bool, RuntimeError> {
        if instance.native.get().is_some() || instance.c_body.is_struct() {
            return Ok(false);
        }
        let class = instance.cls();
        let Some(plan) = self.plan(&class) else {
            return Ok(false);
        };
        if self.enc.protocol < 2 && !plan.slot_names.is_empty() {
            return Ok(false);
        }
        let dict = instance.dict.get_shared();
        if let Some(dict) = &dict {
            let dict = dict.borrow();
            let plain = dict.keys().all(|key| {
                matches!(&key.0, Object::Str(name)
                    if !(name.starts_with("__") && name.ends_with("__")))
            });
            if !plain || (!dict.is_empty() && !plan.has_dict) {
                return Ok(false);
            }
        }
        let dict = dict.filter(|dict| !dict.borrow().is_empty());
        let mut slots = Vec::new();
        if super::slot_state(instance, &plan, &mut slots).is_none() {
            return Ok(false);
        }
        noted(
            self.save_plain_state(value, &class, &plan, dict, &slots),
            || format!("when serializing {} object", class_label(&class)),
        )?;
        Ok(true)
    }

    fn save_plain_state(
        &mut self,
        value: &Object,
        class: &Rc<TypeObject>,
        plan: &Rc<ClassPlan>,
        dict: Option<Rc<RefCell<DictData>>>,
        slots: &[(Object, Object)],
    ) -> Done {
        if self.enc.protocol < 2 {
            // (No slots: the instance as `copyreg._reduce_ex` rebuilds it.)
            let id = identity(value);
            written(
                self.enc
                    .save_instance_reconstructed(value, id, class, plan, None, 0),
            )?;
        } else {
            written(self.enc.save_class(class, plan, 0))?;
            self.enc.writer.commit(false);
            self.write(b")")?;
            self.write(&[0x81])?;
            self.memoize(value)?;
        }
        let note = || format!("when serializing {} state", class_label(class));
        if slots.is_empty() {
            let Some(dict) = dict else {
                return Ok(());
            };
            noted(self.save(&Object::Dict(dict)), note)?;
            return self.write(b"b");
        }
        // The state is the temporary `(dict or None, {slot: value})`.
        self.enc.writer.commit(false);
        noted(self.save(&dict.map_or(Object::None, Object::Dict)), note)?;
        self.enc.writer.commit(false);
        self.write(b"}")?;
        written(self.enc.memoize_anonymous())?;
        let single = slots.len() == 1;
        for batch in slots.chunks(BATCH) {
            if !single {
                self.write(b"(")?;
            }
            for (key, item) in batch {
                let saved = self.save_pair(&Object::new_dict(), key, item);
                noted(
                    noted(saved, || "when serializing tuple item 1".to_owned()),
                    note,
                )?;
            }
            self.write(if single { b"s" } else { b"u" })?;
        }
        if slots.len().is_multiple_of(BATCH) {
            self.write(b"(u")?;
        }
        self.write(&[0x86])?;
        written(self.enc.memoize_anonymous())?;
        self.write(b"b")
    }

    fn is_buffer(&mut self, instance: &Rc<PyInstance>) -> bool {
        let modules = &self.modules;
        let class = self
            .buffer_class
            .get_or_insert_with(|| pickle_attribute(modules, "PickleBuffer"));
        matches!(class, Some(Object::Type(class)) if Rc::ptr_eq(class, &instance.cls()))
    }

    /// A `PickleBuffer` with no buffer callback: its bytes, in band.
    fn save_buffer(&mut self, value: &Object) -> Done {
        if self.enc.protocol < 5 {
            return Err(
                self.error("PickleBuffer can only be pickled with protocol >= 5".to_owned())
            );
        }
        let raw = self.interp.load_attr_public(value, "raw")?;
        let view = self.interp.call_object(raw, &[], &[])?;
        let done = self.save_view(&view);
        let release = self.interp.load_attr_public(&view, "release")?;
        self.interp.call_object(release, &[], &[])?;
        done?;
        self.memoize(value)
    }

    fn save_view(&mut self, view: &Object) -> Done {
        let contiguous = self.interp.load_attr_public(view, "contiguous")?;
        if !self.interp.op_truth(&contiguous)? {
            return Err(self.error(
                "PickleBuffer can not be pickled when pointing to a non-contiguous buffer"
                    .to_owned(),
            ));
        }
        let read_only = self.interp.load_attr_public(view, "readonly")?;
        let read_only = self.interp.op_truth(&read_only)?;
        let copy = self.interp.load_attr_public(view, "tobytes")?;
        let Object::Bytes(data) = self.interp.call_object(copy, &[], &[])? else {
            return Err(type_error("tobytes() should return bytes"));
        };
        written(if read_only {
            self.enc.writer.data(&data, false)
        } else {
            self.enc.writer.bytearray8(&data)
        })
    }

    /// The function the dispatch table holds for `class`.
    fn registered(&self, class: &Rc<TypeObject>) -> Result<Option<Object>, RuntimeError> {
        let table = match (&self.enc.table, &self.enc.resolved) {
            (Some(table), _) => table,
            (None, Some(context)) => &context.dispatch_table,
            (None, None) => return Err(type_error("the pickle module was torn down")),
        };
        let found = table
            .borrow()
            .iter()
            .find(|(key, _)| matches!(&key.0, Object::Type(kind) if Rc::ptr_eq(kind, class)))
            .map(|(_, reduce)| reduce.clone());
        Ok(found)
    }

    /// The reduction of `value` by the dispatch table, `__reduce_ex__` or
    /// `__reduce__`, written.
    fn reduce(&mut self, value: &Object) -> Done {
        let class = crate::builtins::class_of(value);
        let registered = self.registered(&class)?;
        self.reduce_with(value, &class, registered)
    }

    fn reduce_with(
        &mut self,
        value: &Object,
        class: &Rc<TypeObject>,
        registered: Option<Object>,
    ) -> Done {
        let reduced = match registered {
            Some(reduce) => self
                .interp
                .call_object(reduce, std::slice::from_ref(value), &[])?,
            None => match attribute(self.interp, value, "__reduce_ex__")? {
                Some(reduce) => {
                    let protocol = Object::Int(i64::from(self.enc.protocol));
                    self.interp.call_object(reduce, &[protocol], &[])?
                }
                None => match attribute(self.interp, value, "__reduce__")? {
                    Some(reduce) => self.interp.call_object(reduce, &[], &[])?,
                    None => {
                        return Err(
                            self.error(format!("Can't pickle {} object", class_label(class)))
                        )
                    }
                },
            },
        };
        if is_str(&reduced) {
            return self.save_global(value, Some(reduced));
        }
        let done = match &reduced {
            Object::Tuple(parts) if (2..=6).contains(&parts.len()) => {
                self.save_reduce(parts, value)
            }
            _ => match tuple_items(&reduced) {
                Some(parts) if (2..=6).contains(&parts.len()) => self.save_reduce(&parts, value),
                Some(_) => Err(self.error(
                    "tuple returned by __reduce__ must contain 2 through 6 elements".to_owned(),
                )),
                None => Err(self.error(format!(
                    "__reduce__ must return a string or tuple, not {}",
                    type_label(&reduced)
                ))),
            },
        };
        noted(done, || {
            format!("when serializing {} object", class_label(class))
        })
    }

    fn is_iterator(&mut self, value: &Object) -> Result<bool, RuntimeError> {
        let class = Object::Type(crate::builtins::class_of(value));
        Ok(attribute(self.interp, &class, "__next__")?.is_some())
    }

    /// `save_reduce(*parts, obj=value)`.
    #[allow(clippy::too_many_lines)]
    fn save_reduce(&mut self, parts: &[Object], value: &Object) -> Done {
        let given = |index: usize| {
            parts
                .get(index)
                .filter(|part| !matches!(part, Object::None))
        };
        let (function, args) = (&parts[0], &parts[1]);
        let (state, items, pairs, setter) = (given(2), given(3), given(4), given(5));
        if let Some(items) = items {
            if !self.is_iterator(items)? {
                return Err(self.error(format!(
                    "fourth item of the tuple returned by __reduce__ must be an iterator, not {}",
                    type_label(items)
                )));
            }
        }
        if let Some(pairs) = pairs {
            if !self.is_iterator(pairs)? {
                return Err(self.error(format!(
                    "fifth item of the tuple returned by __reduce__ must be an iterator, not {}",
                    type_label(pairs)
                )));
            }
        }
        if let Some(setter) = setter {
            if !crate::builtins::object_is_callable(setter) {
                return Err(self.error(format!(
                    "sixth item of the tuple returned by __reduce__ must be callable, not {}",
                    type_label(setter)
                )));
            }
        }
        if !crate::builtins::object_is_callable(function) {
            return Err(self.error(format!(
                "first item of the tuple returned by __reduce__ must be callable, not {}",
                type_label(function)
            )));
        }
        let Some(items_of_args) = tuple_items(args) else {
            return Err(self.error(format!(
                "second item of the tuple returned by __reduce__ must be a tuple, not {}",
                type_label(args)
            )));
        };
        let label = |what: &str| format!("when serializing {} {what}", type_label(value));

        let name = if self.enc.protocol < 2 {
            String::new()
        } else {
            match attribute(self.interp, function, "__name__")? {
                Some(Object::Str(name)) => name.to_string(),
                _ => String::new(),
            }
        };
        if name == "__newobj_ex__" {
            let [class, args, kwargs] = &items_of_args[..] else {
                return Err(self.error(format!(
                    "__newobj_ex__ expected 3 arguments, got {}",
                    items_of_args.len()
                )));
            };
            self.check_is_class(class, "__newobj_ex__")?;
            if tuple_items(args).is_none() {
                return Err(self.error(format!(
                    "second argument to __newobj_ex__() must be a tuple, not {}",
                    type_label(args)
                )));
            }
            let is_dict = match kwargs {
                Object::Dict(_) => true,
                Object::Instance(instance) => {
                    matches!(instance.native.get(), Some(Object::Dict(_)))
                }
                _ => false,
            };
            if !is_dict {
                return Err(self.error(format!(
                    "third argument to __newobj_ex__() must be a dict, not {}",
                    type_label(kwargs)
                )));
            }
            if self.enc.protocol >= 4 {
                noted(self.save(class), || label("class"))?;
                noted(self.save(args), || label("__new__ arguments"))?;
                noted(self.save(kwargs), || label("__new__ arguments"))?;
                self.write(&[0x92])?;
            } else {
                let made = self.partial_new(class, args, kwargs)?;
                noted(self.save(&made), || label("reconstructor"))?;
                noted(self.save(&Object::new_tuple(Vec::new())), || {
                    label("reconstructor")
                })?;
                self.write(b"R")?;
            }
        } else if name == "__newobj__" {
            let [class, rest @ ..] = &items_of_args[..] else {
                return Err(self.error("__newobj__ expected at least 1 argument, got 0".to_owned()));
            };
            self.check_class(class, value)?;
            noted(self.save(class), || label("class"))?;
            let rest = Object::new_tuple(rest.to_vec());
            noted(self.save(&rest), || label("__new__ arguments"))?;
            self.write(&[0x81])?;
        } else {
            noted(self.save(function), || label("reconstructor"))?;
            noted(self.save(args), || label("reconstructor arguments"))?;
            self.write(b"R")?;
        }

        // An object that its own arguments led back to is written already:
        // what was just put on the stack goes, and it is read back.
        if let Some(index) = self.enc.memo.get(identity(value)) {
            self.write(b"0")?;
            written(self.enc.get(index))?;
        } else {
            self.memoize(value)?;
        }
        if let Some(items) = items {
            self.save_items_from(items, value)?;
        }
        if let Some(pairs) = pairs {
            self.save_pairs_from(pairs, value)?;
        }
        let Some(state) = state else {
            return Ok(());
        };
        let Some(setter) = setter else {
            noted(self.save(state), || label("state"))?;
            return self.write(b"b");
        };
        // `setter(obj, state)`, whose result goes.
        noted(self.save(setter), || label("state setter"))?;
        self.save(value)?;
        noted(self.save(state), || label("state"))?;
        self.write(&[0x86])?;
        self.write(b"R")?;
        self.write(b"0")
    }

    /// `functools.partial(class.__new__, class, *args, **kwargs)`, which a
    /// protocol below 4 calls in place of NEWOBJ_EX.
    fn partial_new(
        &mut self,
        class: &Object,
        args: &Object,
        kwargs: &Object,
    ) -> Result<Object, RuntimeError> {
        let mut given = vec![
            self.interp.load_attr_public(class, "__new__")?,
            class.clone(),
        ];
        given.extend(tuple_items(args).unwrap_or_default());
        let named = match kwargs {
            Object::Dict(named) => Some(named.clone()),
            Object::Instance(instance) => match instance.native.get() {
                Some(Object::Dict(named)) => Some(named.clone()),
                _ => None,
            },
            _ => None,
        };
        let mut pairs = Vec::new();
        for (key, value) in named.iter().flat_map(|named| {
            named
                .borrow()
                .iter()
                .map(|(k, v)| (k.0.clone(), v.clone()))
                .collect::<Vec<_>>()
        }) {
            let Object::Str(key) = key else {
                return Err(type_error("keywords must be strings"));
            };
            pairs.push((key.to_string(), value));
        }
        let Some(partial) = pickle_attribute(&self.modules, "partial") else {
            return Err(type_error("the pickle module was torn down"));
        };
        self.interp.call_object(partial, &given, &pairs)
    }

    /// The first argument of `function` has to be a class.
    fn check_is_class(&self, class: &Object, function: &str) -> Done {
        if matches!(class, Object::Type(_)) {
            return Ok(());
        }
        Err(self.error(format!(
            "first argument to {function}() must be a class, not {}",
            type_label(class)
        )))
    }

    /// The class that `__newobj__`'s arguments start with, checked against
    /// the object being saved.
    fn check_class(&mut self, class: &Object, value: &Object) -> Done {
        self.check_is_class(class, "__newobj__")?;
        let own = self.interp.load_attr_public(value, "__class__")?;
        if !own.is_same(class) {
            let (own, class) = (
                self.interp.repr_object(&own)?,
                self.interp.repr_object(class)?,
            );
            return Err(self.error(format!(
                "first argument to __newobj__() must be {own}, not {class}"
            )));
        }
        Ok(())
    }

    /// The list items an iterator gives, in batches (`batch_list`).
    fn save_items_from(&mut self, items: &Object, value: &Object) -> Done {
        let mut index = 0usize;
        // (A deque's plain values, whose saving can't change the deque: off
        // a copy of them.)
        let plain = match items {
            Object::Instance(it) => {
                crate::stdlib::collections_native::deque_iter_left(it, usize::MAX)
                    .filter(|xs| xs.iter().all(crate::seqiter::plain_value))
                    .and_then(|_| crate::stdlib::collections_native::deque_iter_rest(it))
            }
            _ => None,
        };
        let copied = plain.map(Object::new_tuple).map(|t| {
            let cursor = crate::seqiter::seq_cursor_of(&t).expect("a tuple's cursor");
            Object::Iter(crate::sync::Rc::new(crate::sync::RefCell::new(cursor)))
        });
        let items = copied.as_ref().unwrap_or(items);
        while self.enc.protocol == 0 {
            // (One at a time: no APPENDS.)
            let Some(item) = self.interp.iter_next_object(items.clone())? else {
                return Ok(());
            };
            noted(self.save(&item), || {
                format!("when serializing {} item {index}", type_label(value))
            })?;
            self.write(b"a")?;
            index += 1;
        }
        loop {
            let Some(first) = self.interp.iter_next_object(items.clone())? else {
                return Ok(());
            };
            let mut next = self.interp.iter_next_object(items.clone())?;
            let single = next.is_none();
            if !single {
                self.write(b"(")?;
            }
            let mut count = 1;
            let mut item = first;
            loop {
                noted(self.save(&item), || {
                    format!("when serializing {} item {index}", type_label(value))
                })?;
                index += 1;
                match next.take() {
                    None => break,
                    Some(following) => item = following,
                }
                count += 1;
                if count < BATCH {
                    next = self.interp.iter_next_object(items.clone())?;
                }
            }
            self.write(if single { b"a" } else { b"e" })?;
            if count < BATCH {
                return Ok(());
            }
        }
    }

    /// The dictionary items an iterator gives, in batches (`batch_dict`).
    fn save_pairs_from(&mut self, pairs: &Object, value: &Object) -> Done {
        while self.enc.protocol == 0 {
            let Some((key, item)) = self.next_pair(pairs)? else {
                return Ok(());
            };
            self.save_pair(value, &key, &item)?;
            self.write(b"s")?;
        }
        loop {
            let Some(first) = self.next_pair(pairs)? else {
                return Ok(());
            };
            let mut next = self.next_pair(pairs)?;
            let single = next.is_none();
            if !single {
                self.write(b"(")?;
            }
            let mut count = 1;
            let mut pair = first;
            loop {
                self.save_pair(value, &pair.0, &pair.1)?;
                match next.take() {
                    None => break,
                    Some(following) => pair = following,
                }
                count += 1;
                if count < BATCH {
                    next = self.next_pair(pairs)?;
                }
            }
            self.write(if single { b"s" } else { b"u" })?;
            if count < BATCH {
                return Ok(());
            }
        }
    }

    fn next_pair(&mut self, pairs: &Object) -> Result<Option<(Object, Object)>, RuntimeError> {
        let Some(pair) = self.interp.iter_next_object(pairs.clone())? else {
            return Ok(None);
        };
        match tuple_items(&pair).as_deref() {
            Some([key, item]) => Ok(Some((key.clone(), item.clone()))),
            _ => Err(type_error("dict items iterator must return 2-tuples")),
        }
    }

    fn save_global(&mut self, value: &Object, name: Option<Object>) -> Done {
        let name = match name {
            Some(name) => name,
            None => match attribute(self.interp, value, "__qualname__")? {
                Some(name) if !matches!(name, Object::None) => name,
                _ => self.interp.load_attr_public(value, "__name__")?,
            },
        };
        let module = self.which_module(value, &name)?;
        // (The classes and functions of one Python module share its name's
        // string, and so do a built-in module's in CPython: written once.)
        let module = match (value, module) {
            (Object::Function(_), module) => module,
            (Object::Type(class), module) if !class.flags.is_builtin => module,
            (_, Object::Str(name)) => Object::Str(crate::stdlib::sys::intern_shared(&name)),
            (_, module) => module,
        };
        if self.enc.protocol < 4 {
            return self.save_global_legacy(value, &module, &name);
        }
        self.save(&module)?;
        self.save(&name)?;
        self.write(&[0x93])?;
        self.memoize(value)
    }

    /// The object `name` (dotted: `getattr` calls) of `module` below
    /// protocol 4: GLOBAL, for Python 2 below protocol 3 if asked.
    fn save_global_legacy(&mut self, value: &Object, module: &Object, name: &Object) -> Done {
        let protocol = self.enc.protocol;
        let dotted = text_of(name).unwrap_or_default();
        let mut steps = dotted.split('.');
        let first = steps.next().unwrap_or_default().to_owned();
        let steps: Vec<Object> = steps.map(Object::from_str).collect();
        if !steps.is_empty() {
            let getattr = {
                let builtins = self.interp.builtins_dict();
                let found = builtins.borrow().get(&StrKey("getattr")).cloned();
                found.ok_or_else(|| type_error("the builtins module was torn down"))?
            };
            for _ in &steps {
                self.save(&getattr)?;
                if protocol < 2 {
                    self.write(b"(")?;
                }
            }
        }
        // (A name with surrogates stays as it is, for the error.)
        let mut spelled = [
            text_of(module).map_or_else(|| module.clone(), Object::from_str),
            text_of(name).map_or_else(|| name.clone(), |_| Object::from_str(&first)),
        ];
        if protocol < 3 && self.enc.fix_imports {
            if let ([Object::Str(module), Object::Str(name)], Some(context)) =
                (&spelled, &self.enc.resolved)
            {
                let renamed =
                    super::python2_name(context, module, name, &mut |module: &str, name: &str| {
                        [Object::from_str(module), Object::from_str(name)]
                    });
                let Some(renamed) = renamed else {
                    return Err(raised(
                        "RuntimeError",
                        "_compat_pickle's mappings should hold pairs of strings",
                    ));
                };
                spelled = renamed;
            }
        }
        self.write(b"c")?;
        for (part, kind) in spelled.iter().zip(["module", "global"]) {
            match part {
                Object::Str(text) if protocol == 3 || text.is_ascii() => {
                    let text = text.clone();
                    self.write(text.as_bytes())?;
                }
                _ => {
                    let shown = self.interp.repr_object(part)?;
                    let error = self.error(format!(
                        "can't pickle {kind} identifier {shown} using pickle protocol {protocol}"
                    ));
                    // What encoding it says is the error's context.
                    let points = crate::stdlib::codecs_engine::str_codepoints(part);
                    let encoded = points.map_or(Ok(Vec::new()), |points| {
                        if protocol == 3 {
                            crate::stdlib::codecs_engine::utf8_encode(&points, "strict")
                        } else {
                            crate::stdlib::codecs_engine::ascii_encode(&points, "strict")
                        }
                    });
                    return Err(match encoded {
                        Ok(_) => error,
                        Err(why) => crate::stdlib::io::chain_context(error, why),
                    });
                }
            }
            self.write(b"\n")?;
        }
        for step in &steps {
            self.save(step)?;
            self.write(if protocol < 2 { b"t" } else { &[0x86] })?;
            self.write(b"R")?;
        }
        self.memoize(value)
    }

    /// `whichmodule(value, name)`: the module that holds `value` under the
    /// dotted `name`. Read off `sys.modules` when every step is a plain
    /// dictionary's; else `pickle.whichmodule`, which imports, looks
    /// through every module, or raises.
    fn which_module(&mut self, value: &Object, name: &Object) -> Result<Object, RuntimeError> {
        if let Object::Str(dotted) = name {
            let module = attribute(self.interp, value, "__module__")?;
            if let Some(module @ Object::Str(_)) = module {
                let Object::Str(module_name) = &module else {
                    unreachable!()
                };
                if classes::resolve_value(&self.modules, module_name, dotted)
                    .is_some_and(|found| found.is_same(value))
                {
                    return Ok(module);
                }
            }
        }
        let Some(find) = pickle_attribute(&self.modules, "whichmodule") else {
            return Err(type_error("the pickle module was torn down"));
        };
        self.interp
            .call_object(find, &[value.clone(), name.clone()], &[])
    }
}

fn is_str(value: &Object) -> bool {
    match value {
        Object::Str(_) | Object::WStr(_) => true,
        Object::Instance(instance) => {
            matches!(
                instance.native.get(),
                Some(Object::Str(_) | Object::WStr(_))
            )
        }
        _ => false,
    }
}

/// The text of a string or of a string subclass's instance, unless it has
/// surrogates.
fn text_of(value: &Object) -> Option<String> {
    match value {
        Object::Str(text) => Some(text.to_string()),
        Object::Instance(instance) => match instance.native.get() {
            Some(Object::Str(text)) => Some(text.to_string()),
            _ => None,
        },
        _ => None,
    }
}

/// The items of a tuple or of a tuple subclass's instance.
pub(in crate::stdlib::pickle_accel) fn tuple_items(value: &Object) -> Option<Vec<Object>> {
    match value {
        Object::Tuple(items) => Some(items.to_vec()),
        Object::Instance(instance) => match instance.native.get() {
            Some(Object::Tuple(items)) => Some(items.to_vec()),
            _ => None,
        },
        _ => None,
    }
}
