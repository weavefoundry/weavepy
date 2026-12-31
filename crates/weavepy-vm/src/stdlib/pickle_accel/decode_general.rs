//! The unpickler for what the decoder in the parent module declines: a
//! stream that calls (REDUCE, NEWOBJ_EX, `__setstate__`), names functions
//! or classes with hooks of their own, or fills a container subclass.
//!
//! [`scan`] walks the stream first and runs no code: its instructions, their
//! arguments, the stack's heights and the memo's slots must all be in order,
//! or the Python unpickler gets the stream (and reports what is wrong with
//! it). [`run`] then does what `Modules/_pickle.c` does for each
//! instruction, calling the interpreter where the C unpickler calls Python;
//! whatever that raises is the call's own result.

use super::classes;
use super::encode::general::{is_attribute_error, pickle_error, tuple_items};
use super::{decimal, float_line, forward, raw_unicode, DecodeContext, Opcodes, Reader};
use super::{BUILD, GLOBAL, NEWOBJ, STACK_GLOBAL};
use crate::error::{type_error, RuntimeError};
use crate::object::{DictKey, Object};
use crate::shared_value::{SharedSlice, SharedStr};
use crate::sync::{Rc, RefCell};
use crate::types::TypeObject;
use crate::Interpreter;
use num_bigint::BigInt;

type Done = Result<(), RuntimeError>;

/// UTF-8 text in which surrogates may be encoded too (`surrogatepass`).
fn text_of(bytes: &[u8]) -> Option<Object> {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Some(Object::Str(SharedStr::from(text)));
    }
    let mut points = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while !rest.is_empty() {
        if let [0xed, second @ 0xa0..=0xbf, third @ 0x80..=0xbf, tail @ ..] = rest {
            points.push(0xd000 | u32::from(second & 0x3f) << 6 | u32::from(third & 0x3f));
            rest = tail;
            continue;
        }
        let width = match rest[0] {
            0..=0x7f => 1,
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => return None,
        };
        let text = std::str::from_utf8(rest.get(..width)?).ok()?;
        points.push(u32::from(text.chars().next()?));
        rest = &rest[width..];
    }
    Some(Object::WStr(SharedSlice::from(points)))
}

/// The scan's picture of the stack: its height, the marks, and the memo
/// slots written so far.
#[derive(Default)]
struct Heights {
    height: usize,
    marks: Vec<usize>,
    memo: Vec<bool>,
    memo_len: usize,
    /// How many slots earlier loads filled, before [`Self::memo`]'s.
    base: usize,
}

impl Heights {
    fn fence(&self) -> usize {
        self.marks.last().copied().unwrap_or(0)
    }

    /// `count` values above the last mark replaced by `result`.
    fn replace(&mut self, count: usize, result: usize) -> Option<()> {
        if self.height - self.fence() < count {
            return None;
        }
        self.height = self.height - count + result;
        Some(())
    }

    /// The values above the last mark, which goes: their number.
    fn drop_mark(&mut self) -> Option<usize> {
        let mark = self.marks.pop()?;
        let count = self.height - mark;
        self.height = mark;
        Some(count)
    }

    fn put(&mut self, slot: usize) -> Option<()> {
        if self.height <= self.fence() {
            return None;
        }
        let Some(slot) = slot.checked_sub(self.base) else {
            return Some(());
        };
        if slot >= self.memo.len() {
            // (A pickler numbers its slots in turn. A stream that skips
            // ahead by more is not worth a table here.)
            if slot > self.memo.len() + 1024 {
                return None;
            }
            self.memo.resize(slot + 1, false);
        }
        if !std::mem::replace(&mut self.memo[slot], true) {
            self.memo_len += 1;
        }
        Some(())
    }

    fn get(&mut self, slot: usize) -> Option<()> {
        self.height += 1;
        let Some(slot) = slot.checked_sub(self.base) else {
            return Some(());
        };
        self.memo.get(slot).copied().filter(|&set| set).map(drop)
    }
}

/// Whether [`run`] can take the whole stream: the instructions it uses.
/// (`base` slots of the memo are filled already.)
fn scan(data: &[u8], proto: u8, start: usize, base: usize) -> Option<Opcodes> {
    let mut opcodes = Opcodes([false; 256]);
    if start != 0 {
        opcodes.insert(0x80);
    }
    let mut reader = Reader::new(data, start);
    let mut at = Heights {
        base,
        ..Heights::default()
    };
    loop {
        let opcode = reader.byte()?;
        opcodes.insert(opcode);
        match opcode {
            b'.' => {
                at.replace(1, 0)?;
                return Some(opcodes);
            }
            0x95 => reader.frame()?,
            b'(' => at.marks.push(at.height),
            0x94 => at.put(base + at.memo_len)?,
            b'q' => at.put(usize::from(reader.byte()?))?,
            b'r' => at.put(usize::try_from(reader.u32()?).ok()?)?,
            b'p' => at.put(reader.slot_line()?)?,
            b'h' => at.get(usize::from(reader.byte()?))?,
            b'j' => at.get(usize::try_from(reader.u32()?).ok()?)?,
            b'g' => at.get(reader.slot_line()?)?,
            b'N' | 0x88 | 0x89 | b']' | b'}' | b')' | 0x8f => at.height += 1,
            b'K' => {
                reader.byte()?;
                at.height += 1;
            }
            b'M' => {
                reader.read(2)?;
                at.height += 1;
            }
            b'J' => {
                reader.read(4)?;
                at.height += 1;
            }
            b'G' => {
                reader.read(8)?;
                at.height += 1;
            }
            0x8a | 0x8b => {
                long_bytes(&mut reader, opcode)?;
                at.height += 1;
            }
            0x8c | b'X' | 0x8d => {
                let text = sized(&mut reader, opcode)?;
                if !text.is_ascii() && std::str::from_utf8(text).is_err() {
                    text_of(text)?;
                }
                at.height += 1;
            }
            b'C' | b'B' | 0x8e | 0x96 => {
                sized(&mut reader, opcode)?;
                at.height += 1;
            }
            b'I' | b'L' => {
                integer_line(opcode, reader.line()?)?;
                at.height += 1;
            }
            b'F' => {
                float_line(reader.line()?)?;
                at.height += 1;
            }
            b'V' => {
                raw_unicode(reader.line()?)?;
                at.height += 1;
            }
            0x85..=0x87 => at.replace(usize::from(opcode - 0x84), 1)?,
            b't' | b'l' | 0x91 => {
                at.drop_mark()?;
                at.height += 1;
            }
            b'd' => {
                if at.drop_mark()? % 2 != 0 {
                    return None;
                }
                at.height += 1;
            }
            b'a' => at.replace(2, 1)?,
            b's' => at.replace(3, 1)?,
            b'e' | 0x90 => {
                at.drop_mark()?;
                at.replace(1, 1)?;
            }
            b'u' => {
                if at.drop_mark()? % 2 != 0 {
                    return None;
                }
                at.replace(1, 1)?;
            }
            b'0' => {
                if at.marks.last() == Some(&at.height) {
                    at.marks.pop();
                } else {
                    at.replace(1, 0)?;
                }
            }
            b'1' => {
                at.drop_mark()?;
            }
            b'2' => at.replace(1, 2)?,
            // (Below protocol 3 a name read off the stack would go through
            // `fix_imports` too: no pickler writes one.)
            STACK_GLOBAL if proto >= 4 => at.replace(2, 1)?,
            GLOBAL => {
                for _ in 0..2 {
                    let line = reader.line()?;
                    if line.is_empty() || std::str::from_utf8(line).is_err() {
                        return None;
                    }
                }
                at.height += 1;
            }
            b'R' | NEWOBJ | BUILD => at.replace(2, 1)?,
            0x92 => at.replace(3, 1)?,
            // Persistent IDs, extension codes, external buffers, Python 2's
            // strings and old-style instances.
            _ => return None,
        }
    }
}

/// The counted bytes that follow a text or bytes instruction.
#[inline]
fn sized<'a>(reader: &mut Reader<'a>, opcode: u8) -> Option<&'a [u8]> {
    let size = match opcode {
        0x8c | b'C' => usize::from(reader.byte()?),
        b'X' | b'B' => usize::try_from(reader.u32()?).ok()?,
        _ => reader.size64()?,
    };
    reader.read(size)
}

fn long_bytes<'a>(reader: &mut Reader<'a>, opcode: u8) -> Option<&'a [u8]> {
    let size = if opcode == 0x8a {
        usize::from(reader.byte()?)
    } else {
        usize::try_from(i32::from_le_bytes(reader.read(4)?.try_into().ok()?)).ok()?
    };
    reader.read(size)
}

fn integer_line(opcode: u8, line: &[u8]) -> Option<Object> {
    match (opcode, line) {
        (b'I', b"01") => Some(Object::Bool(true)),
        (b'I', b"00") => Some(Object::Bool(false)),
        (b'L', [digits @ .., b'L']) => decimal(digits),
        _ => decimal(line),
    }
}

/// `data`'s value and the memo's, when the scan takes the stream and `validate` its
/// instructions; `None` before any code has run. `base` is the memo an
/// unpickler's earlier loads left: a slot of it that the stream fills again
/// changes there, and the values given are those that come after it.
pub(super) fn decode_general(
    interp: &mut Interpreter,
    data: &[u8],
    fix_imports: bool,
    validate: impl FnOnce(&Opcodes) -> bool,
    context: &dyn Fn() -> Option<DecodeContext>,
    base: Option<&Rc<RefCell<Vec<Object>>>>,
) -> Option<Result<(Object, Vec<Object>), RuntimeError>> {
    let (proto, start) = match data {
        [0x80, proto @ 2..=5, _, ..] => (*proto, 2),
        [] | [0x80, ..] => return None,
        _ => (0, 0),
    };
    let base_len = base.map_or(0, |base| base.borrow().len());
    let opcodes = scan(data, proto, start, base_len)?;
    if !validate(&opcodes) {
        return None;
    }
    let context = context()?;
    let mut machine = Machine {
        interp,
        context,
        stack: Vec::with_capacity(16),
        marks: Vec::new(),
        memo: Vec::with_capacity(16),
        memo_len: 0,
        base: base.cloned(),
        base_len,
        proto,
        fix_imports,
        plain: Vec::new(),
    };
    let mut reader = Reader::new(data, start);
    Some(loop {
        match machine.step(&mut reader) {
            // (The scan went through the same reads and heights.)
            None => {
                break Err(pickle_error(
                    &machine.context.modules,
                    "UnpicklingError",
                    "pickle data was truncated".to_owned(),
                ))
            }
            Some(Err(error)) => break Err(error),
            Some(Ok(None)) => {}
            Some(Ok(Some(value))) => {
                // (A slot the stream skipped holds nothing to read back.)
                let memo = std::mem::take(&mut machine.memo);
                let memo = memo
                    .into_iter()
                    .map(|slot| slot.unwrap_or(Object::None))
                    .collect();
                break Ok((value, memo));
            }
        }
    })
}

/// How an instance of a class met in the stream is made and filled.
struct Known {
    class: Rc<TypeObject>,
    version: u64,
    /// The class has none of the hooks a decoded instance would run.
    plain: bool,
    /// Its instances have a `__dict__`.
    has_dict: bool,
}

struct Machine<'a> {
    interp: &'a mut Interpreter,
    context: DecodeContext,
    stack: Vec<Object>,
    marks: Vec<usize>,
    /// The slots after those of [`Self::base`].
    memo: Vec<Option<Object>>,
    memo_len: usize,
    base: Option<Rc<RefCell<Vec<Object>>>>,
    base_len: usize,
    proto: u8,
    fix_imports: bool,
    plain: Vec<Known>,
}

impl Machine<'_> {
    fn put(&mut self, slot: usize) -> Option<()> {
        let value = self.stack.last()?.clone();
        let Some(slot) = slot.checked_sub(self.base_len) else {
            let old = std::mem::replace(self.base.as_ref()?.borrow_mut().get_mut(slot)?, value);
            drop(old);
            return Some(());
        };
        if slot >= self.memo.len() {
            self.memo.resize(slot + 1, None);
        }
        if self.memo[slot].replace(value).is_none() {
            self.memo_len += 1;
        }
        Some(())
    }

    fn get(&mut self, slot: usize) -> Option<()> {
        let value = match slot.checked_sub(self.base_len) {
            Some(slot) => self.memo.get(slot)?.clone()?,
            None => self.base.as_ref()?.borrow().get(slot)?.clone(),
        };
        self.stack.push(value);
        Some(())
    }

    /// One instruction: the value at STOP. `None` where the stream isn't
    /// what [`scan`] saw.
    #[allow(clippy::too_many_lines)]
    fn step(&mut self, reader: &mut Reader<'_>) -> Option<Result<Option<Object>, RuntimeError>> {
        let opcode = reader.byte()?;
        let value = match opcode {
            b'.' => return Some(Ok(Some(self.stack.pop()?))),
            0x95 => {
                reader.frame()?;
                return Some(Ok(None));
            }
            b'(' => {
                self.marks.push(self.stack.len());
                return Some(Ok(None));
            }
            0x94 | b'q' | b'r' | b'p' => {
                let slot = match opcode {
                    0x94 => self.base_len + self.memo_len,
                    b'q' => usize::from(reader.byte()?),
                    b'r' => usize::try_from(reader.u32()?).ok()?,
                    _ => reader.slot_line()?,
                };
                self.put(slot)?;
                return Some(Ok(None));
            }
            b'h' | b'j' | b'g' => {
                let slot = match opcode {
                    b'h' => usize::from(reader.byte()?),
                    b'j' => usize::try_from(reader.u32()?).ok()?,
                    _ => reader.slot_line()?,
                };
                self.get(slot)?;
                return Some(Ok(None));
            }
            b'N' => Object::None,
            0x88 => Object::Bool(true),
            0x89 => Object::Bool(false),
            b'K' => Object::Int(i64::from(reader.byte()?)),
            b'M' => Object::Int(i64::from(u16::from_le_bytes(
                reader.read(2)?.try_into().ok()?,
            ))),
            b'J' => Object::Int(i64::from(i32::from_le_bytes(
                reader.read(4)?.try_into().ok()?,
            ))),
            0x8a | 0x8b => {
                Object::int_from_bigint(BigInt::from_signed_bytes_le(long_bytes(reader, opcode)?))
            }
            b'G' => {
                let value = f64::from_be_bytes(reader.read(8)?.try_into().ok()?);
                Object::Float(crate::object::tag_unpacked_nan(value))
            }
            b'I' | b'L' => integer_line(opcode, reader.line()?)?,
            b'F' => Object::Float(crate::object::tag_nan(float_line(reader.line()?)?)),
            b'V' => Object::Str(SharedStr::from(raw_unicode(reader.line()?)?.as_str())),
            0x8c | b'X' | 0x8d => text_of(sized(reader, opcode)?)?,
            b'C' | b'B' | 0x8e => Object::new_bytes(sized(reader, opcode)?),
            0x96 => Object::new_bytearray(sized(reader, opcode)?),
            b']' => tracked(Object::new_list(Vec::new())),
            b'}' => tracked(Object::new_dict()),
            0x8f => tracked(Object::new_set()),
            b')' => Object::new_tuple(Vec::new()),
            0x85..=0x87 => {
                let begin = self.stack.len().checked_sub(usize::from(opcode - 0x84))?;
                tracked(Object::new_tuple(self.stack.split_off(begin)))
            }
            b't' => {
                let mark = self.marks.pop()?;
                tracked(Object::new_tuple(self.stack.split_off(mark)))
            }
            b'l' => {
                let mark = self.marks.pop()?;
                tracked(Object::new_list(self.stack.split_off(mark)))
            }
            b'0' => {
                if self.marks.last() == Some(&self.stack.len()) {
                    self.marks.pop();
                } else {
                    self.stack.pop()?;
                }
                return Some(Ok(None));
            }
            b'1' => {
                let mark = self.marks.pop()?;
                self.stack.truncate(mark);
                return Some(Ok(None));
            }
            b'2' => self.stack.last()?.clone(),
            GLOBAL => {
                let module = std::str::from_utf8(reader.line()?).ok()?;
                let name = std::str::from_utf8(reader.line()?).ok()?;
                match self.find_class(module, name) {
                    Ok(found) => found,
                    Err(error) => return Some(Err(error)),
                }
            }
            _ => return Some(self.apply(opcode)?.map(|()| None)),
        };
        self.stack.push(value);
        Some(Ok(None))
    }

    /// An instruction that takes values off the stack and may run code.
    fn apply(&mut self, opcode: u8) -> Option<Done> {
        let result = match opcode {
            b'a' => {
                let begin = self.stack.len().checked_sub(1)?;
                return Some(self.append(begin));
            }
            b'e' => {
                let mark = self.marks.pop()?;
                return Some(self.append(mark));
            }
            b's' => {
                let begin = self.stack.len().checked_sub(2)?;
                return Some(self.set_items(begin));
            }
            b'u' => {
                let mark = self.marks.pop()?;
                return Some(self.set_items(mark));
            }
            0x90 => {
                let mark = self.marks.pop()?;
                return Some(self.add_items(mark));
            }
            BUILD => {
                let state = self.stack.pop()?;
                let target = self.stack.last()?.clone();
                return Some(self.build(&target, state));
            }
            b'd' => {
                let mark = self.marks.pop()?;
                self.stack.insert(mark, tracked(Object::new_dict()));
                return Some(self.set_items(mark + 1));
            }
            0x91 => {
                let mark = self.marks.pop()?;
                let items = self.stack.split_off(mark);
                self.frozenset(items)
            }
            STACK_GLOBAL => {
                let name = self.stack.pop()?;
                let module = self.stack.pop()?;
                match (&module, &name) {
                    (Object::Str(module), Object::Str(name)) => self.find_class(module, name),
                    _ => Err(pickle_error(
                        &self.context.modules,
                        "UnpicklingError",
                        "STACK_GLOBAL requires str".to_owned(),
                    )),
                }
            }
            b'R' => {
                let args = self.stack.pop()?;
                let callable = self.stack.pop()?;
                self.reduce(callable, &args)
            }
            NEWOBJ => {
                let args = self.stack.pop()?;
                let class = self.stack.pop()?;
                self.new_object(&class, &args, None)
            }
            0x92 => {
                let kwargs = self.stack.pop()?;
                let args = self.stack.pop()?;
                let class = self.stack.pop()?;
                self.new_object(&class, &args, Some(&kwargs))
            }
            _ => return None,
        };
        Some(result.map(|value| self.stack.push(value)))
    }

    /// `find_class(module, name)`.
    fn find_class(&mut self, module: &str, name: &str) -> Result<Object, RuntimeError> {
        let renamed = if self.proto < 3 && self.fix_imports {
            // (`None`: a mapping that isn't the module's own. It reads as
            // empty.)
            forward(&self.context, module, name).flatten()
        } else {
            None
        };
        let (module, name) = match &renamed {
            Some((module, name)) => (module.as_str(), name.as_str()),
            None => (module, name),
        };
        let dotted = self.proto >= 4 && name.contains('.');
        if dotted || !name.contains('.') {
            if let Some(found) = classes::resolve_value(&self.context.modules, module, name) {
                return Ok(found);
            }
        }
        let import = self
            .interp
            .module_attr("builtins", "__import__")
            .ok_or_else(|| type_error("the builtins module was torn down"))?;
        let module_name = Object::from_str(module);
        self.interp.call_object(
            import,
            std::slice::from_ref(&module_name),
            &[("level".to_owned(), Object::Int(0))],
        )?;
        let modules = Object::Dict(self.context.modules.clone());
        let found = self.interp.subscr_get_public(&modules, &module_name)?;
        if !dotted {
            return self.interp.load_attr_public(&found, name);
        }
        let mut value = found;
        for part in name.split('.') {
            value = match self.interp.load_attr_public(&value, part) {
                Ok(value) => value,
                Err(error) if is_attribute_error(&error) => {
                    let (path, module) = (
                        self.interp.repr_object(&Object::from_str(name))?,
                        self.interp.repr_object(&module_name)?,
                    );
                    return Err(crate::error::attribute_error(format!(
                        "Can't resolve path {path} on module {module}"
                    )));
                }
                Err(error) => return Err(error),
            };
        }
        Ok(value)
    }

    fn reduce(&mut self, callable: Object, args: &Object) -> Result<Object, RuntimeError> {
        match args {
            Object::Tuple(items) => self.interp.call_object(callable, items, &[]),
            _ => match tuple_items(args) {
                Some(items) => self.interp.call_object(callable, &items, &[]),
                None => Err(type_error("argument list must be a tuple")),
            },
        }
    }

    /// What is known of `class`, made again if the class changed.
    fn known(&mut self, class: &Rc<TypeObject>) -> (bool, bool) {
        let version = class.attr_version.get();
        if let Some(known) = self
            .plain
            .iter()
            .find(|known| Rc::ptr_eq(&known.class, class) && known.version == version)
        {
            return (known.plain, known.has_dict);
        }
        let layout = if version != 0 && classes::ambient_state_is_plain() {
            classes::plain_layout(class, classes::DECODE_HOOKS)
        } else {
            None
        };
        // `object.__new__` refuses a class with abstract methods.
        let abstract_methods = match class.lookup("__abstractmethods__") {
            None => false,
            Some(Object::FrozenSet(names)) => !names.is_empty(),
            Some(_) => true,
        };
        let known = Known {
            class: class.clone(),
            version,
            plain: layout.is_some() && !abstract_methods && classes::benign_metaclass(class),
            has_dict: layout == Some(true),
        };
        let answer = (known.plain, known.has_dict);
        if self.plain.len() < 32 {
            self.plain.push(known);
        }
        answer
    }

    /// `cls.__new__(cls, *args, **kwargs)`.
    fn new_object(
        &mut self,
        class: &Object,
        args: &Object,
        kwargs: Option<&Object>,
    ) -> Result<Object, RuntimeError> {
        let what = if kwargs.is_some() {
            "NEWOBJ_EX"
        } else {
            "NEWOBJ"
        };
        let bad = |machine: &Self, message: String| {
            Err(pickle_error(
                &machine.context.modules,
                "UnpicklingError",
                message,
            ))
        };
        let Some(items) = tuple_items(args) else {
            return bad(
                self,
                format!(
                    "{what} args argument must be a tuple, not {}",
                    crate::builtins::class_of(args).name
                ),
            );
        };
        if let (Object::Type(class), true, None) = (class, items.is_empty(), kwargs) {
            if self.known(class).0 {
                let instance = if class.native_kind.get() == 0
                    && !class.flags.is_builtin
                    && !class.instances_need_finalize()
                {
                    crate::types::PyInstance::new_deferred(class.clone())
                } else {
                    let instance = Rc::new(crate::types::PyInstance::new(class.clone()));
                    crate::gc_trace::track(&Object::Instance(instance.clone()));
                    instance
                };
                return Ok(Object::Instance(instance));
            }
        }
        if let (Object::Type(class), None) = (class, kwargs) {
            if !class.flags.is_builtin {
                if let Some(made) = self.interp.new_around(class, &items) {
                    return Ok(made);
                }
            }
        }
        if !matches!(class, Object::Type(_)) {
            return bad(
                self,
                format!(
                    "{what} class argument must be a type, not {}",
                    crate::builtins::class_of(class).name
                ),
            );
        }
        let mut named = Vec::new();
        match kwargs {
            None => {}
            Some(Object::Dict(kwargs)) => {
                for (key, value) in kwargs.borrow().iter() {
                    let Object::Str(name) = &key.0 else {
                        return Err(type_error("keywords must be strings"));
                    };
                    named.push((name.to_string(), value.clone()));
                }
            }
            Some(kwargs) => {
                return bad(
                    self,
                    format!(
                        "{what} kwargs argument must be a dict, not {}",
                        crate::builtins::class_of(kwargs).name
                    ),
                )
            }
        }
        let new = self.interp.load_attr_public(class, "__new__")?;
        let mut all = Vec::with_capacity(items.len() + 1);
        all.push(class.clone());
        all.extend(items);
        self.interp.call_object(new, &all, &named)
    }

    /// The values from `begin` on, appended to the one below them.
    fn append(&mut self, begin: usize) -> Done {
        let Some(target) = begin
            .checked_sub(1)
            .and_then(|i| self.stack.get(i))
            .cloned()
        else {
            return Err(type_error("unpickling stack underflow"));
        };
        if self.stack.len() == begin {
            return Ok(());
        }
        if let Object::List(list) = &target {
            list.borrow_mut().extend(self.stack.drain(begin..));
            return Ok(());
        }
        let items = self.stack.split_off(begin);
        match self.interp.load_attr_public(&target, "extend") {
            Ok(extend) => {
                let items = tracked(Object::new_list(items));
                self.interp.call_object(extend, &[items], &[])?;
            }
            Err(error) if is_attribute_error(&error) => {
                // (For objects that only have `append`.)
                let append = self.interp.load_attr_public(&target, "append")?;
                for item in items {
                    self.interp.call_object(append.clone(), &[item], &[])?;
                }
            }
            Err(error) => return Err(error),
        }
        Ok(())
    }

    fn set_items(&mut self, begin: usize) -> Done {
        let Some(target) = begin
            .checked_sub(1)
            .and_then(|i| self.stack.get(i))
            .cloned()
        else {
            return Err(type_error("unpickling stack underflow"));
        };
        let mut items = self.stack.split_off(begin).into_iter();
        while let (Some(key), Some(value)) = (items.next(), items.next()) {
            match &target {
                Object::Dict(dict) if crate::seqiter::plain_hashable(&key, 0) => {
                    let replaced = dict.borrow_mut().insert(DictKey(key), value);
                    drop(replaced);
                }
                _ => self.interp.subscr_set_public(&target, &key, value)?,
            }
        }
        Ok(())
    }

    fn add_items(&mut self, begin: usize) -> Done {
        let Some(target) = begin
            .checked_sub(1)
            .and_then(|i| self.stack.get(i))
            .cloned()
        else {
            return Err(type_error("unpickling stack underflow"));
        };
        let items = self.stack.split_off(begin);
        if let Object::Set(set) = &target {
            if items
                .iter()
                .all(|item| crate::seqiter::plain_hashable(item, 0))
            {
                let mut set = set.borrow_mut();
                for item in items {
                    set.insert(DictKey(item));
                }
                return Ok(());
            }
        }
        let types = crate::builtin_types::builtin_types();
        if crate::builtins::class_of(&target).is_subclass_of(&types.set_) {
            let update = self
                .interp
                .load_attr_public(&Object::Type(types.set_.clone()), "update")?;
            let items = tracked(Object::new_list(items));
            self.interp.call_object(update, &[target, items], &[])?;
            return Ok(());
        }
        let add = self.interp.load_attr_public(&target, "add")?;
        for item in items {
            self.interp.call_object(add.clone(), &[item], &[])?;
        }
        Ok(())
    }

    fn frozenset(&mut self, items: Vec<Object>) -> Result<Object, RuntimeError> {
        let kind = Object::Type(crate::builtin_types::builtin_types().frozenset_.clone());
        let items = tracked(Object::new_list(items));
        self.interp.call_object(kind, &[items], &[])
    }

    /// BUILD: `__setstate__(state)`, or the default way to fill an
    /// instance's `__dict__` and slots.
    fn build(&mut self, target: &Object, state: Object) -> Done {
        let mut known = (false, false);
        if let Object::Instance(instance) = target {
            let class = instance.cls();
            known = self.known(&class);
            let own = |name: &str| {
                known.1
                    && instance.dict.get_shared().is_some_and(|dict| {
                        dict.borrow().contains_key(&crate::object::StrKey(name))
                    })
            };
            // (Without `__getattr__`, a name no class has isn't there.)
            known.0 = known.0 && !own("__setstate__");
        }
        if !known.0 {
            let absent = matches!(target, Object::Instance(instance) if {
                let class = instance.cls();
                class.lookup("__setstate__").is_none()
                    && class.lookup("__getattr__").is_none()
                    && Interpreter::default_getattribute(&class)
                    && instance.dict.get_shared().is_none_or(|dict| {
                        !dict.borrow().contains_key(&crate::object::StrKey("__setstate__"))
                    })
            });
            if !absent {
                match self.interp.load_attr_public(target, "__setstate__") {
                    Ok(set) => {
                        self.interp.call_object(set, &[state], &[])?;
                        return Ok(());
                    }
                    Err(error) if is_attribute_error(&error) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        let (state, slots) = match tuple_items(&state).as_deref() {
            Some([state, slots]) => (state.clone(), slots.clone()),
            _ => (state, Object::None),
        };
        if !matches!(state, Object::None) {
            let Some(entries) = dict_entries(&state) else {
                return Err(pickle_error(
                    &self.context.modules,
                    "UnpicklingError",
                    "state is not a dictionary".to_owned(),
                ));
            };
            self.fill_dict(target, known, entries)?;
        }
        if !matches!(slots, Object::None) {
            let Some(entries) = dict_entries(&slots) else {
                return Err(pickle_error(
                    &self.context.modules,
                    "UnpicklingError",
                    "slot state is not a dictionary".to_owned(),
                ));
            };
            for (name, value) in entries {
                let Object::Str(name) = &name else {
                    return Err(type_error("attribute name must be string"));
                };
                self.interp.store_attr_public(target, name, value)?;
            }
        }
        Ok(())
    }

    /// `target.__dict__[sys.intern(key)] = value` for each entry.
    fn fill_dict(
        &mut self,
        target: &Object,
        known: (bool, bool),
        entries: Vec<(Object, Object)>,
    ) -> Done {
        if let (Object::Instance(instance), (true, true)) = (target, known) {
            if entries.iter().all(|(key, _)| matches!(key, Object::Str(_))) {
                instance.ensure_gc_tracked();
                let mut dict = instance.dict_cell().borrow_mut();
                let mut replaced = Vec::new();
                for (key, value) in entries {
                    let Object::Str(name) = &key else {
                        continue;
                    };
                    let name = Object::Str(crate::stdlib::sys::intern_shared(name));
                    // (What a value replaces may run code as it goes.)
                    replaced.extend(dict.insert(DictKey(name), value));
                }
                drop(dict);
                drop(replaced);
                return Ok(());
            }
        }
        let dict = self.interp.load_attr_public(target, "__dict__")?;
        for (key, value) in entries {
            let key = match &key {
                Object::Str(name) => Object::Str(crate::stdlib::sys::intern_shared(name)),
                _ => key,
            };
            self.interp.subscr_set_public(&dict, &key, value)?;
        }
        Ok(())
    }
}

fn dict_entries(value: &Object) -> Option<Vec<(Object, Object)>> {
    let entries = |dict: &crate::sync::RefCell<crate::object::DictData>| {
        dict.borrow()
            .iter()
            .map(|(key, value)| (key.0.clone(), value.clone()))
            .collect()
    };
    match value {
        Object::Dict(dict) => Some(entries(dict)),
        Object::Instance(instance) => match instance.native.get() {
            Some(Object::Dict(dict)) => Some(entries(dict)),
            _ => None,
        },
        _ => None,
    }
}

fn tracked(value: Object) -> Object {
    crate::gc_trace::track(&value);
    value
}
