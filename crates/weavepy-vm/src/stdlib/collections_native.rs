//! `_weave_collections`: native sequence operations for the Python
//! `_collections.deque` stand-in.
//!
//! CPython documents `deque.append`/`appendleft`/`pop`/`popleft` as
//! thread-safe (the C deque mutates under the GIL, and the
//! free-threaded build wraps each method in a per-object critical
//! section). `queue.SimpleQueue`, `asyncio`'s `call_soon_threadsafe`
//! (an `append` from a foreign thread against the loop's `popleft`),
//! and `ThreadPoolExecutor`'s work queue all lean on that guarantee.
//! A pure-Python method body is not atomic in WeavePy: the GIL is handed
//! off at eval-breaker checkpoints inside the method, and under
//! `-X gil=0` two threads run the body concurrently, so a racing pair
//! of `popleft` calls could both read the same slot and lose a head
//! increment (the item was delivered twice and another never at all:
//! `test_rfc0076_gil0`'s `ThreadPoolExecutor.map` hung on the missing
//! future).
//!
//! The end operations run the whole operation while holding the
//! backing list's `GilCell` borrow. A builtin call has no eval-breaker
//! checkpoint, so the operation is atomic under the GIL; under `gil=0`
//! the cell's reentrant mutex serialises concurrent callers. They are
//! adopted by `_collections.deque` the same way `_queue.SimpleQueue`
//! adopts `_weave_queue.simplequeue_put`: as class attributes with
//! `binds_instance`, so `d.append` is a `builtin_function_or_method`
//! like the C accelerator's.
//!
//! The layout mirrors the Python class: `_data` is the backing list,
//! `_head` the count of consumed slots at its front, `_maxlen` the
//! bound (or `None`), `_state` the mutation counter live iterators
//! compare against.

use crate::sync::Rc;
use crate::sync::RefCell;

use crate::error::{index_error, runtime_error, stop_iteration, type_error, RuntimeError};
use crate::import::ModuleCache;
use crate::object::{BuiltinFn, DictData, DictKey, Object, PyModule};

/// The receiver must be a deque instance (any class whose `_data` slot
/// is the backing list). CPython's method descriptor rejects a foreign
/// receiver with this exact wording (gh-92063).
/// A deque's state, read once per operation: the backing list, and the
/// `_head` / `_maxlen` / `_state` slots through one borrow of the slot
/// store (each was a separate borrow and name scan before).
struct DequeState<'a> {
    slots: crate::sync::RefMut<'a, crate::types::SlotStorage>,
    data: Rc<RefCell<Vec<Object>>>,
}

/// The slot names, interned: a slot key stored through the attribute
/// machinery shares the interned storage, so the hinted lookups settle on
/// one pointer compare instead of comparing the bytes.
struct SlotNames {
    data: crate::shared_value::SharedStr,
    head: crate::shared_value::SharedStr,
    maxlen: crate::shared_value::SharedStr,
    state: crate::shared_value::SharedStr,
    deq: crate::shared_value::SharedStr,
    index: crate::shared_value::SharedStr,
    deq_state: crate::shared_value::SharedStr,
}

/// The first interpreter thread's interned names (a thread interning
/// its own copies only misses the pointer compare, never the lookup).
static NAMES: std::sync::OnceLock<SlotNames> = std::sync::OnceLock::new();

/// The interned slot names.
#[inline]
fn names() -> &'static SlotNames {
    NAMES.get_or_init(|| {
        let intern = |n: &str| match crate::stdlib::sys::intern_name(n) {
            Object::Str(s) => s,
            _ => unreachable!("names intern as strings"),
        };
        SlotNames {
            data: intern("_data"),
            head: intern("_head"),
            maxlen: intern("_maxlen"),
            state: intern("_state"),
            deq: intern("_deq"),
            index: intern("_index"),
            deq_state: intern("_deq_state"),
        }
    })
}

// The slot positions `deque.__init__` assigns in order (hints only; the
// name is always verified).
const SLOT_DATA: usize = 0;
const SLOT_HEAD: usize = 1;
const SLOT_MAXLEN: usize = 2;
const SLOT_STATE: usize = 3;

fn head_of(slots: &crate::types::SlotStorage) -> usize {
    match slots.get_hinted(SLOT_HEAD, &names().head) {
        Some(Object::Int(h)) if *h >= 0 => *h as usize,
        _ => 0,
    }
}

fn set_head_of(slots: &mut crate::types::SlotStorage, h: usize) {
    match slots.get_hinted_mut(SLOT_HEAD, &names().head) {
        Some(slot) => *slot = Object::Int(h as i64),
        None => slots
            .insert("_head", Object::Int(h as i64))
            .map_or((), drop),
    }
}

fn maxlen_of(slots: &crate::types::SlotStorage) -> Option<usize> {
    match slots.get_hinted(SLOT_MAXLEN, &names().maxlen) {
        Some(Object::Int(m)) if *m >= 0 => Some(*m as usize),
        _ => None,
    }
}

fn bump_state_of(slots: &mut crate::types::SlotStorage) {
    match slots.get_hinted_mut(SLOT_STATE, &names().state) {
        Some(Object::Int(s)) => *s = s.wrapping_add(1),
        Some(slot) => *slot = Object::Int(1),
        None => slots.insert("_state", Object::Int(1)).map_or((), drop),
    }
}

impl DequeState<'_> {
    fn head(&self) -> usize {
        head_of(&self.slots)
    }

    fn set_head(&mut self, h: usize) {
        set_head_of(&mut self.slots, h);
    }

    fn maxlen(&self) -> Option<usize> {
        maxlen_of(&self.slots)
    }

    fn bump_state(&mut self) {
        bump_state_of(&mut self.slots);
    }
}

/// The slot layouts a deque's and its iterators' native methods found led
/// by their names (see `SlotStorage::leading_memo`).
static DEQUE_LAYOUT: crate::types::LayoutMemo = crate::types::LayoutMemo::new();
static ITER_LAYOUT: crate::types::LayoutMemo = crate::types::LayoutMemo::new();

/// A deque's slot storage and backing list, borrowed without guards
/// when nothing holds either (the end operations run no Python code
/// while they use them; the free-threaded build's shared cells always
/// take the guarded path). `None` sends the operation to that path.
// The `&mut` out of `&[Object]` is the point: both cells are checked
// unguarded (`peek_mut` returns `None` if any guard is live) and neither
// reference outlives the native call, which runs no Python.
#[allow(clippy::mut_from_ref)]
#[inline(always)]
fn fast_parts(args: &[Object]) -> Option<Fast<'_>> {
    let Object::Instance(inst) = args.first()? else {
        return None;
    };
    // SAFETY: see above — no guard is live on either cell (`peek_mut`
    // checks), and neither reference outlives the native call.
    let slots = unsafe { inst.slots.peek_mut() }?;
    let n = names();
    let [data, head, maxlen, state] =
        slots.leading_memo_mut(&DEQUE_LAYOUT, [&n.data, &n.head, &n.maxlen, &n.state])?;
    let Object::List(data) = data else {
        return None;
    };
    // The list lives in its own allocation, held by the `_data` slot,
    // which the operations never rebind.
    let data: *const RefCell<Vec<Object>> = Rc::as_ptr(data);
    // SAFETY: as above.
    let d = unsafe { (*data).peek_mut() }?;
    Some(Fast {
        d,
        head,
        maxlen,
        state,
    })
}

/// A deque's backing list and its `_head`, `_maxlen` and `_state` slots,
/// borrowed unguarded (see [`fast_parts`]) and found in one pass over
/// the slot store.
struct Fast<'a> {
    d: &'a mut Vec<Object>,
    head: &'a mut Object,
    maxlen: &'a Object,
    state: &'a mut Object,
}

impl Fast<'_> {
    #[inline]
    fn head(&self) -> usize {
        match *self.head {
            Object::Int(h) if h >= 0 => h as usize,
            _ => 0,
        }
    }

    #[inline]
    fn set_head(&mut self, h: usize) {
        match &mut *self.head {
            Object::Int(slot) => *slot = h as i64,
            slot => *slot = Object::Int(h as i64),
        }
    }

    #[inline]
    fn maxlen(&self) -> Option<usize> {
        match *self.maxlen {
            Object::Int(m) if m >= 0 => Some(m as usize),
            _ => None,
        }
    }

    #[inline]
    fn bump_state(&mut self) {
        match &mut *self.state {
            Object::Int(s) => *s = s.wrapping_add(1),
            slot => *slot = Object::Int(1),
        }
    }

    /// [`popleft_locked`] over the unguarded parts; `None` (nothing
    /// touched) on an empty deque.
    #[inline]
    fn popleft(&mut self) -> Option<Object> {
        let mut h = self.head();
        let d = &mut *self.d;
        if h >= d.len() {
            return None;
        }
        let x = std::mem::replace(&mut d[h], Object::None);
        h += 1;
        if h >= d.len() {
            d.clear();
            h = 0;
        } else if h >= 32 && h * 2 >= d.len() {
            d.drain(..h);
            h = 0;
        }
        self.bump_state();
        self.set_head(h);
        Some(x)
    }
}

/// The deque operations a compiled caller may run directly (see
/// [`fast_op`]); `0` names none. The JIT's method registry carries one
/// per builtin (`leaf_builtins::register_jit_method`).
pub(crate) const OP_APPEND: u8 = 1;
pub(crate) const OP_APPENDLEFT: u8 = 2;
pub(crate) const OP_POP: u8 = 3;
pub(crate) const OP_POPLEFT: u8 = 4;
pub(crate) const OP_LEN: u8 = 5;
pub(crate) const OP_BOOL: u8 = 6;
pub(crate) const OP_GETITEM: u8 = 7;
/// A forward (`_deque_iterator`) or reverse iterator step; the receiver
/// is the iterator.
pub(crate) const OP_NEXT: u8 = 8;
pub(crate) const OP_RNEXT: u8 = 9;

/// Whether direct operation `op` returns a deque element (arithmetic on
/// the result then speculates the integer lane).
pub(crate) fn op_returns_element(op: u8) -> bool {
    matches!(op, OP_POP | OP_POPLEFT | OP_GETITEM | OP_NEXT | OP_RNEXT)
}

thread_local! {
    /// This thread's `deque.__len__` builtin (see [`is_deque_len`]).
    static DEQUE_LEN: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Whether `b` is this thread's `deque.__len__`, whose length
/// [`fast_op`]'s `OP_LEN` reads straight off a deque receiver.
#[inline]
pub(crate) fn is_deque_len(b: &Rc<crate::object::BuiltinFn>) -> bool {
    DEQUE_LEN.with(std::cell::Cell::get) == Rc::as_ptr(b) as usize
}

thread_local! {
    /// This thread's `deque.__iter__` builtin (see [`iterates_natively`]).
    static DEQUE_ITER: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The version token of the class last found to keep the native
/// `__iter__` and `__len__` (a token names one state of one class, and
/// none is zero).
static NATIVE_ITER_VER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether `iter()` and `len()` of `inst` are the native deque ones: a
/// deque, or a subclass that overrides neither. Remembered for the class
/// last asked about.
#[inline]
fn iterates_natively(inst: &crate::types::PyInstance) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    if crate::gil::free_threading_enabled() {
        return false;
    }
    let cls = inst.cls_raw();
    let ver = cls.attr_version.get();
    if ver == NATIVE_ITER_VER.load(Relaxed) {
        return true;
    }
    if ver != 0 && ver == FOREIGN_ITER_VER.load(Relaxed) {
        return false;
    }
    iterates_natively_slow(cls, ver)
}

/// The version token of the class last found NOT to keep the deque's
/// `__iter__` and `__len__` (`list(od)` asks of an `OrderedDict` first).
static FOREIGN_ITER_VER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cold]
#[inline(never)]
fn iterates_natively_slow(cls: &crate::types::TypeObject, ver: u64) -> bool {
    let is = |name: &str, p: usize| {
        p != 0
            && matches!(cls.lookup(name), Some(Object::Builtin(b)) if Rc::as_ptr(&b) as usize == p)
    };
    let ok = is("__iter__", DEQUE_ITER.with(std::cell::Cell::get))
        && is("__len__", DEQUE_LEN.with(std::cell::Cell::get));
    if ok {
        NATIVE_ITER_VER.store(ver, std::sync::atomic::Ordering::Relaxed);
    } else {
        FOREIGN_ITER_VER.store(ver, std::sync::atomic::Ordering::Relaxed);
    }
    ok
}

/// The items of a deque whose class keeps the native `__iter__` and
/// `__len__`, in order, as iterating it would collect them (`list(d)`,
/// `tuple(d)`, `sorted(d)`): copied off its backing list with no iterator
/// made. `None` for anything else.
pub(crate) fn deque_items(v: &Object) -> Option<Vec<Object>> {
    let Object::Instance(inst) = v else {
        return None;
    };
    if !iterates_natively(inst) {
        return None;
    }
    // SAFETY: no guard is live on the cells (`peek` checks), and nothing
    // runs code before the views end with this call.
    let ds = unsafe { inst.slots.peek() }?;
    let n = names();
    let [data, head, _, _] =
        ds.leading_memo(&DEQUE_LAYOUT, [&n.data, &n.head, &n.maxlen, &n.state])?;
    let Object::List(data) = data else {
        return None;
    };
    let h = match *head {
        Object::Int(h) if h >= 0 => h as usize,
        _ => 0,
    };
    // SAFETY: as above.
    let d = unsafe { data.peek() }?;
    Some(d[h.min(d.len())..].to_vec())
}

/// [`deque_items`]'s items read in place by `f`, which must run no code
/// (`sum(d)` of plain numbers, where the copy cost more than the sum).
pub(crate) fn deque_with_items<R>(v: &Object, f: impl FnOnce(&[Object]) -> R) -> Option<R> {
    let Object::Instance(inst) = v else {
        return None;
    };
    if !iterates_natively(inst) {
        return None;
    }
    // SAFETY: as `deque_items`'; `f` runs no code, so the views outlive
    // nothing that could change the cells.
    let ds = unsafe { inst.slots.peek() }?;
    let n = names();
    let [data, head, _, _] =
        ds.leading_memo(&DEQUE_LAYOUT, [&n.data, &n.head, &n.maxlen, &n.state])?;
    let Object::List(data) = data else {
        return None;
    };
    let h = match *head {
        Object::Int(h) if h >= 0 => h as usize,
        _ => 0,
    };
    // SAFETY: as above.
    let d = unsafe { data.peek() }?;
    Some(f(&d[h.min(d.len())..]))
}

/// `iter(d)` of a deque whose class keeps the native `__iter__`, for a
/// `for` loop's `GET_ITER` in compiled code: the iterator
/// [`deque_make_iter`] builds, which runs no Python code. `None` for
/// anything else.
pub(crate) fn deque_iter_lane(v: &Object) -> Option<Object> {
    let Object::Instance(inst) = v else {
        return None;
    };
    // (Any other instance, told by its slots' layout before its class's
    // version, as in `deque_for_step`.)
    // SAFETY: a look at the layout, with no view kept.
    if DEQUE_LAYOUT.is_set()
        && unsafe { inst.slots.peek() }?
            .leading_memo_hit::<4>(&DEQUE_LAYOUT)
            .is_none()
    {
        return None;
    }
    if !iterates_natively(inst) {
        return None;
    }
    deque_make_iter(std::slice::from_ref(v), false).ok()
}

/// `reversed(d)` of a deque whose class keeps the native `__iter__` and
/// `__reversed__`, as [`deque_iter_lane`] makes `iter(d)`.
pub(crate) fn deque_reversed_lane(v: &Object) -> Option<Object> {
    let Object::Instance(inst) = v else {
        return None;
    };
    if !iterates_natively(inst) {
        return None;
    }
    let cls = inst.cls_raw();
    let native = cls.memo_verdict(crate::types::Verdict::ReversePlain, "", || {
        matches!(
            (cls.lookup_with_owner("__reversed__"), cls.lookup_with_owner("__iter__")),
            (Some((Object::Builtin(_), a)), Some((_, b))) if Rc::ptr_eq(&a, &b)
        )
    });
    if !native {
        return None;
    }
    deque_make_iter(std::slice::from_ref(v), true).ok()
}

/// [`deque_iter_lane`] for a `for` loop whose `FOR_ITER` takes the
/// iterator at once, where nothing else sees it: an empty deque's loop
/// gets `empty()` (an exhausted iterator, which ends it as the deque's
/// own would, nothing being able to change the deque in between).
pub(crate) fn deque_loop_iter(v: &Object, empty: impl FnOnce() -> Object) -> Option<Object> {
    let Object::Instance(inst) = v else {
        return None;
    };
    // SAFETY: a look at the layout, with no view kept.
    if DEQUE_LAYOUT.is_set()
        && unsafe { inst.slots.peek() }?
            .leading_memo_hit::<4>(&DEQUE_LAYOUT)
            .is_none()
    {
        return None;
    }
    if !iterates_natively(inst) {
        return None;
    }
    if matches!(fast_op(OP_BOOL, v, None), Some(Object::Bool(false))) {
        return Some(empty());
    }
    deque_make_iter(std::slice::from_ref(v), false).ok()
}

/// One deque operation's common case on `recv` (and its one argument),
/// over the unguarded views [`fast_parts`] takes: the whole operation,
/// or `None` with nothing touched when it needs the full body (a guarded
/// cell, a foreign receiver, an empty deque's `IndexError`, an index out
/// of range or not an exact `int`). The builtins' fast paths and the
/// JIT's direct calls share it; it runs no Python code. Inlined, so a
/// builtin's constant `op` folds the dispatch away.
#[inline(always)]
pub(crate) fn fast_op(op: u8, recv: &Object, arg: Option<&Object>) -> Option<Object> {
    if op >= OP_NEXT {
        let Object::Instance(iterator) = recv else {
            return None;
        };
        return deque_next_fast(iterator, op == OP_RNEXT);
    }
    match fast_parts(std::slice::from_ref(recv)) {
        Some(f) => on_parts(f, op, arg),
        None => guarded_op(op, recv, arg),
    }
}

/// [`fast_op`] where cells are borrowed through their guards, other threads
/// running Python code without the GIL or reading the interpreter's state
/// (`faulthandler.dump_traceback_later`'s).
#[cold]
#[inline(never)]
fn guarded_op(op: u8, recv: &Object, arg: Option<&Object>) -> Option<Object> {
    if !crate::sync::cells_unguarded() {
        return None;
    }
    let Object::Instance(inst) = recv else {
        return None;
    };
    let mut slots = inst.slots.try_borrow_mut().ok()?;
    let n = names();
    let [data, head, maxlen, state] =
        slots.leading_memo_mut(&DEQUE_LAYOUT, [&n.data, &n.head, &n.maxlen, &n.state])?;
    let Object::List(data) = data else {
        return None;
    };
    let data = data.clone();
    let mut d = data.try_borrow_mut().ok()?;
    let parts = Fast {
        d: &mut d,
        head,
        maxlen,
        state,
    };
    on_parts(parts, op, arg)
}

/// [`fast_op`] over a deque's parts.
#[inline(always)]
fn on_parts(mut f: Fast<'_>, op: u8, arg: Option<&Object>) -> Option<Object> {
    match op {
        OP_APPEND => {
            let x = arg?;
            f.bump_state();
            f.d.push(x.clone());
            let trimmed = match f.maxlen() {
                Some(m) if f.d.len() - f.head() > m => f.popleft(),
                _ => None,
            };
            drop(trimmed);
            Some(Object::None)
        }
        OP_APPENDLEFT => {
            let x = arg?;
            f.bump_state();
            let mut h = f.head().min(f.d.len());
            if h == 0 {
                h = std::cmp::max(8, f.d.len() / 2);
                grow_front(f.d, h);
            }
            h -= 1;
            f.d[h] = x.clone();
            f.set_head(h);
            let trimmed = match f.maxlen() {
                Some(m) if f.d.len() - h > m => f.d.pop(),
                _ => None,
            };
            drop(trimmed);
            Some(Object::None)
        }
        OP_POP => {
            let h = f.head();
            if f.d.len() <= h {
                return None;
            }
            f.bump_state();
            let x = f.d.pop().expect("len checked");
            // An emptied deque keeps a short free prefix for the next
            // `appendleft` instead of splicing a new one.
            if f.d.len() == h && h > 32 {
                f.d.clear();
                f.set_head(0);
            }
            Some(x)
        }
        OP_POPLEFT => f.popleft(),
        OP_LEN => Some(Object::Int(f.d.len().saturating_sub(f.head()) as i64)),
        OP_BOOL => Some(Object::Bool(f.d.len() > f.head())),
        OP_GETITEM => {
            let Some(&Object::Int(i)) = arg else {
                return None;
            };
            let h = f.head();
            let n = f.d.len().saturating_sub(h) as i64;
            let index = if i < 0 { i + n } else { i };
            (0..n)
                .contains(&index)
                .then(|| f.d[h + index as usize].clone())
        }
        _ => None,
    }
}

fn receiver<'a>(args: &'a [Object], method: &str) -> Result<DequeState<'a>, RuntimeError> {
    let recv = args
        .first()
        .ok_or_else(|| type_error(format!("unbound method deque.{method}() needs an argument")))?;
    if let Object::Instance(inst) = recv {
        let slots = inst.slots.borrow_mut();
        if let Some(Object::List(data)) = slots.get_hinted(SLOT_DATA, &names().data) {
            let data = data.clone();
            return Ok(DequeState { slots, data });
        }
    }
    Err(type_error(format!(
        "descriptor '{method}' for 'collections.deque' objects doesn't apply to a '{}' object",
        crate::builtins::class_of(recv).name
    )))
}

/// Read-only helper for the iterator paths that still address the
/// instance directly.
fn popleft_locked(st: &mut DequeState<'_>, d: &mut Vec<Object>) -> Result<Object, RuntimeError> {
    let mut h = st.head();
    if h >= d.len() {
        return Err(index_error("pop from an empty deque"));
    }
    st.bump_state();
    let x = std::mem::replace(&mut d[h], Object::None);
    h += 1;
    if h >= d.len() {
        d.clear();
        h = 0;
    } else if h >= 32 && h * 2 >= d.len() {
        d.drain(..h);
        h = 0;
    }
    st.set_head(h);
    Ok(x)
}

/// Room for `slack` more items before the deque's backing list: the list
/// rebuilt with that many empty slots first and its items moved in after
/// them (a splice at the front wrote and moved each item one at a time).
fn grow_front(d: &mut Vec<Object>, slack: usize) {
    let mut grown = Vec::with_capacity(slack + d.len());
    grown.resize(slack, Object::None);
    grown.append(d);
    *d = grown;
}

/// `d.extend(items)` (or `extendleft`) of a list's or tuple's items over
/// the deque's unguarded parts (see [`fast_parts`]), as
/// [`deque_extend_items`] takes them in: the items `maxlen` trimmed, for
/// the caller to release once nothing is borrowed. `None`, having done
/// nothing, when the parts are borrowed or the source is the deque's own
/// list.
fn deque_extend_fast(recv: &Object, src: &Object, left: bool) -> Option<Vec<Object>> {
    let mut f = fast_parts(std::slice::from_ref(recv))?;
    let items: &[Object] = match src {
        Object::List(l) => {
            if std::ptr::eq(l.as_ptr().cast_const(), &raw const *f.d) {
                return None;
            }
            // SAFETY: another list than the deque's (checked above), read
            // while nothing here runs code.
            unsafe { l.peek() }?
        }
        Object::Tuple(t) => t,
        _ => return None,
    };
    // (As `deque_extend_items` leaves out what `maxlen` would trim at once.)
    let items = &items[f.maxlen().map_or(0, |m| items.len().saturating_sub(m))..];
    let mut trimmed = Vec::new();
    f.bump_state();
    let mut h = f.head().min(f.d.len());
    if left {
        let need = items.len();
        if h < need {
            let slack = need.max((f.d.len() - h) / 2).max(8) - h;
            grow_front(f.d, slack);
            h += slack;
        }
        for item in items {
            h -= 1;
            // (The free prefix holds placeholders.)
            let old = std::mem::replace(&mut f.d[h], item.clone());
            if !matches!(old, Object::None) {
                trimmed.push(old);
            }
        }
        f.set_head(h);
        if let Some(m) = f.maxlen() {
            while f.d.len() - h > m {
                trimmed.extend(f.d.pop());
            }
        }
    } else {
        crate::object::extend_cloned(f.d, items);
        if let Some(m) = f.maxlen() {
            let live = f.d.len() - h;
            if live > m {
                trimmed.extend(f.d.drain(..h + live - m).skip(h));
                f.set_head(0);
            }
        }
    }
    Some(trimmed)
}

/// `_extend_items(d, items, left)`: `d.extend(items)` (or `extendleft`)
/// for a list or tuple of items, all at once, with the trimming `maxlen`
/// calls for; `False`, having done nothing, for any other source (the
/// Python method iterates it).
fn deque_extend_items(args: &[Object]) -> Result<Object, RuntimeError> {
    let [_, src, left] = args else {
        return Err(type_error(
            "_extend_items() takes a deque, items and a side",
        ));
    };
    let left = left.is_truthy();
    let mut st = receiver(&args[..1], "extend")?;
    // Items that `maxlen` would trim as soon as they went in (all but the
    // last `maxlen` of the source, which every item already held goes out
    // before) are left out: the source still holds them, so trimming them
    // would release nothing.
    let skip = |n: usize| st.maxlen().map_or(0, |m| n.saturating_sub(m));
    let items: Vec<Object> = match src {
        Object::List(l) => {
            let l = l.borrow();
            crate::object::cloned_vec(&l[skip(l.len())..])
        }
        Object::Tuple(t) => crate::object::cloned_vec(&t[skip(t.len())..]),
        _ => return Ok(Object::Bool(false)),
    };
    let data = st.data.clone();
    let mut trimmed = Vec::new();
    {
        let mut d = data.borrow_mut();
        st.bump_state();
        let mut h = st.head().min(d.len());
        if left {
            let need = items.len();
            if h < need {
                let slack = need.max((d.len() - h) / 2).max(8) - h;
                grow_front(&mut d, slack);
                h += slack;
            }
            for item in items {
                h -= 1;
                // (The free prefix holds placeholders, which need no
                // release.)
                let old = std::mem::replace(&mut d[h], item);
                if !matches!(old, Object::None) {
                    trimmed.push(old);
                }
            }
            st.set_head(h);
            if let Some(m) = st.maxlen() {
                while d.len() - h > m {
                    trimmed.extend(d.pop());
                }
            }
        } else {
            d.extend(items);
            if let Some(m) = st.maxlen() {
                // The oldest items out in one cut, in the order `popleft`
                // takes them (the free prefix before the head holds only
                // placeholders).
                let live = d.len() - h;
                if live > m {
                    trimmed.extend(d.drain(..h + live - m).skip(h));
                    st.set_head(0);
                }
            }
        }
    }
    drop(st);
    drop(trimmed);
    Ok(Object::Bool(true))
}

/// Whether `item == x` is settled without Python code: `Some(eq)` when
/// both are plain values (`int`, `float`, `bool`, `None`, `str`, `bytes`)
/// or the same object, `None` when an `__eq__` might run.
fn plain_eq(item: &Object, x: &Object) -> Option<bool> {
    fn plain(o: &Object) -> bool {
        matches!(
            o,
            Object::Int(_)
                | Object::Float(_)
                | Object::Bool(_)
                | Object::None
                | Object::Str(_)
                | Object::Bytes(_)
        )
    }
    if item.is_same(x) {
        return Some(true);
    }
    if plain(item) && plain(x) {
        return Some(item.eq_value(x));
    }
    crate::plain_compare(item, x, weavepy_compiler::CompareKind::Eq)
}

/// `_plain_find(items, x, start, stop)`: the first index in
/// `items[start:stop]` of an item equal to `x`, `-1` for none, when every
/// comparison is settled natively ([`plain_eq`]); `None` (the Python
/// loop's to answer) otherwise.
fn deque_plain_find(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::List(items), x, Object::Int(start), Object::Int(stop)] = args else {
        return Ok(Object::None);
    };
    let items = items.borrow();
    let stop = usize::try_from(*stop).unwrap_or(0).min(items.len());
    let start = usize::try_from(*start).unwrap_or(0).min(stop);
    for (i, item) in items[start..stop].iter().enumerate() {
        match plain_eq(item, x) {
            Some(true) => return Ok(Object::Int((start + i) as i64)),
            Some(false) => {}
            None => return Ok(Object::None),
        }
    }
    Ok(Object::Int(-1))
}

/// `_plain_count(items, x)`: how many items equal `x`, when every
/// comparison is settled natively; `None` otherwise.
fn deque_plain_count(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::List(items), x] = args else {
        return Ok(Object::None);
    };
    let mut n = 0;
    for item in items.borrow().iter() {
        match plain_eq(item, x) {
            Some(hit) => n += i64::from(hit),
            None => return Ok(Object::None),
        }
    }
    Ok(Object::Int(n))
}

thread_local! {
    /// This thread's `deque.__contains__` (see [`deque_contains_method`]).
    static DEQUE_CONTAINS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The version token of the class last found to keep the native
/// `__contains__` (see [`NATIVE_ITER_VER`]).
static NATIVE_CONTAINS_VER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `x in d` for a deque (`inst`) whose items and `x` compare natively
/// ([`plain_eq`]): searched in place, with no Python code run. `None`
/// (nothing decided) when a comparison might run an `__eq__`, or the
/// cells are guarded.
fn deque_plain_contains(inst: &crate::types::PyInstance, x: &Object) -> Option<bool> {
    // SAFETY: no guard is live on the cells (`peek` checks), and nothing
    // runs code before the views end with this call.
    let ds = unsafe { inst.slots.peek() }?;
    let n = names();
    let [data, head, _, _] =
        ds.leading_memo(&DEQUE_LAYOUT, [&n.data, &n.head, &n.maxlen, &n.state])?;
    let Object::List(data) = data else {
        return None;
    };
    let h = match *head {
        Object::Int(h) if h >= 0 => h as usize,
        _ => 0,
    };
    // SAFETY: as above.
    let d = unsafe { data.peek() }?;
    for item in &d[h.min(d.len())..] {
        let eq = plain_eq(item, x)
            .or_else(|| crate::plain_compare(item, x, weavepy_compiler::CompareKind::Eq))?;
        if eq {
            return Some(true);
        }
    }
    Some(false)
}

/// Whether `inst`'s class keeps the deque's native iteration, length and
/// equality.
pub(crate) fn is_deque(inst: &crate::types::PyInstance) -> bool {
    use crate::types::Dunder;
    let cls = inst.cls_raw();
    let kept = |d: Dunder| cls.dunder(d).present() && !cls.dunder(d).is_function();
    iterates_natively(inst) && kept(Dunder::Eq) && kept(Dunder::Ne)
}

/// `x in d` for an instance whose class keeps the deque's native
/// `__contains__` (remembered for the class last asked about), where
/// [`deque_plain_contains`] settles it. `None` for anything else.
pub(crate) fn deque_contains_fast(inst: &crate::types::PyInstance, x: &Object) -> Option<bool> {
    use std::sync::atomic::Ordering::Relaxed;
    if crate::gil::free_threading_enabled() {
        return None;
    }
    let cls = inst.cls_raw();
    let ver = cls.attr_version.get();
    if ver != NATIVE_CONTAINS_VER.load(Relaxed) {
        let want = DEQUE_CONTAINS.with(std::cell::Cell::get);
        match cls.lookup("__contains__") {
            Some(Object::Builtin(b)) if want != 0 && Rc::as_ptr(&b) as usize == want => {}
            _ => return None,
        }
        NATIVE_CONTAINS_VER.store(ver, Relaxed);
    }
    deque_plain_contains(inst, x)
}

/// `_contains_method(fallback)`: a deque's `__contains__`, which searches
/// plain items natively (see [`deque_plain_contains`]) and calls the
/// Python function `fallback` with the same arguments for anything else.
fn deque_contains_method(args: &[Object]) -> Result<Object, RuntimeError> {
    let [fallback] = args else {
        return Err(type_error("_contains_method() takes a fallback"));
    };
    let fallback = fallback.clone();
    let method = Rc::new(BuiltinFn {
        name: "__contains__",
        binds_instance: true,
        call: Box::new(move |a: &[Object]| {
            if let [Object::Instance(recv), x] = a {
                if let Some(hit) = deque_plain_contains(recv, x) {
                    return Ok(Object::Bool(hit));
                }
            }
            let interp = crate::builtins::reentrant_interp()?;
            let globals = interp.builtins_dict();
            interp.call(&fallback, a, &[], &globals)
        }),
        call_kw: None,
    });
    DEQUE_CONTAINS.with(|c| c.set(Rc::as_ptr(&method) as usize));
    Ok(Object::Builtin(method))
}

/// `_eq_method(fallback, unequal)`: a deque's `__eq__` (or `__ne__`),
/// which compares two deques of plain items natively, declines any object
/// of another built-in kind, and calls the Python function `fallback` with
/// the same arguments for the rest.
fn deque_eq_method(args: &[Object]) -> Result<Object, RuntimeError> {
    use weavepy_compiler::CompareKind;
    let [fallback, Object::Bool(unequal)] = args else {
        return Err(type_error("_eq_method() takes a fallback and a bool"));
    };
    let fallback = fallback.clone();
    let (name, op) = if *unequal {
        ("__ne__", CompareKind::NotEq)
    } else {
        ("__eq__", CompareKind::Eq)
    };
    Ok(Object::Builtin(Rc::new(BuiltinFn {
        name,
        binds_instance: true,
        call: Box::new(move |a: &[Object]| {
            if let [x @ Object::Instance(_), y] = a {
                if !matches!(y, Object::Instance(_) | Object::Foreign(_)) {
                    return Ok(crate::vm_singletons::not_implemented());
                }
                if let Some(r) = crate::deque_items_compare(x, y, op, 0) {
                    return Ok(Object::Bool(r));
                }
            }
            let interp = crate::builtins::reentrant_interp()?;
            let globals = interp.builtins_dict();
            interp.call(&fallback, a, &[], &globals)
        }),
        call_kw: None,
    })))
}

/// The operations [`deque_plain_method`] serves.
const PM_INDEX: i64 = 0;
const PM_REMOVE: i64 = 1;
const PM_INSERT: i64 = 2;
const PM_REVERSE: i64 = 3;
const PM_CLEAR: i64 = 4;

/// `_plain_method(fallback, op)`: a deque's `index(x)`, `remove(x)`,
/// `insert(i, x)`, `reverse()` or `clear()` (by `op`, one of the `PM_`
/// codes) run in place when every comparison it makes is settled natively
/// ([`plain_eq`]) and nothing else can run, and the Python function
/// `fallback` called with the same arguments for anything else (a bounded
/// deque's insert, `index` with bounds, an item with its own `__eq__`).
/// Each took a Python method's frame (`d.index(x)` three times CPython's
/// instructions).
fn deque_plain_method(args: &[Object]) -> Result<Object, RuntimeError> {
    let [fallback, Object::Int(op)] = args else {
        return Err(type_error(
            "_plain_method() takes a fallback and an operation",
        ));
    };
    let (fallback, op) = (fallback.clone(), *op);
    let name = match op {
        PM_INDEX => "index",
        PM_REMOVE => "remove",
        PM_INSERT => "insert",
        PM_REVERSE => "reverse",
        _ => "clear",
    };
    Ok(Object::Builtin(Rc::new(BuiltinFn {
        name,
        binds_instance: true,
        call: Box::new(move |a: &[Object]| {
            let mut released = Vec::new();
            let r = deque_plain_step(op, a, &mut released);
            // (Items the step let go of die past its views.)
            drop(released);
            if let Some(r) = r {
                return r;
            }
            let interp = crate::builtins::reentrant_interp()?;
            let globals = interp.builtins_dict();
            interp.call(&fallback, a, &[], &globals)
        }),
        call_kw: None,
    })))
}

/// [`deque_plain_method`]'s in-place step: `None`, nothing changed, for
/// anything it leaves to the Python method. Items it removes go to
/// `released`, for the caller to drop once the deque's cells are let go.
fn deque_plain_step(
    op: i64,
    a: &[Object],
    released: &mut Vec<Object>,
) -> Option<Result<Object, RuntimeError>> {
    let (recv @ Object::Instance(_), rest) = a.split_first()? else {
        return None;
    };
    let mut st = receiver(std::slice::from_ref(recv), "deque").ok()?;
    let data = st.data.clone();
    let mut d = data.try_borrow_mut().ok()?;
    let h = st.head().min(d.len());
    let find = |d: &[Object], x: &Object| -> Option<Option<usize>> {
        for (i, item) in d[h..].iter().enumerate() {
            if plain_eq(item, x)? {
                return Some(Some(i));
            }
        }
        Some(None)
    };
    Some(match (op, rest) {
        (PM_INDEX, [x]) => match find(&d, x)? {
            Some(i) => Ok(Object::Int(i as i64)),
            None => Err(crate::error::value_error("deque.index(x): x not in deque")),
        },
        (PM_REMOVE, [x]) => match find(&d, x)? {
            Some(i) => {
                st.bump_state();
                released.push(d.remove(h + i));
                Ok(Object::None)
            }
            None => Err(crate::error::value_error("deque.remove(x): x not in deque")),
        },
        (PM_INSERT, [Object::Int(i), x]) => {
            if st.maxlen().is_some() {
                return None;
            }
            st.bump_state();
            if h > 0 {
                released.extend(d.drain(..h));
                st.set_head(0);
            }
            // (`list.insert`'s placement: from the end when negative,
            // clamped to the ends.)
            let n = d.len() as i64;
            let at = if *i < 0 { (i + n).max(0) } else { (*i).min(n) };
            d.insert(at as usize, x.clone());
            Ok(Object::None)
        }
        // (No mutation to a live iterator, as CPython's `deque_reverse`
        // leaves its state.)
        (PM_REVERSE, []) => {
            d[h..].reverse();
            Ok(Object::None)
        }
        (PM_CLEAR, []) => {
            st.bump_state();
            released.append(&mut d);
            st.set_head(0);
            Ok(Object::None)
        }
        _ => return None,
    })
}

/// The items of `it` onto the deque `recv`, for as long as no step runs
/// code: whether that was all of them. The deque's parts are held
/// meanwhile, so a step that reads them (its own iterator's, a callback's)
/// isn't one of those.
fn deque_take_quietly(
    interp: &crate::Interpreter,
    recv: &Object,
    it: &Object,
) -> Result<bool, RuntimeError> {
    if !matches!(it, Object::Iter(_) | Object::LazyIter(_)) {
        return Ok(false);
    }
    /// How many items leave a bounded deque before they're let go of.
    const TRIMMED: usize = 64;
    loop {
        let mut trimmed = Vec::new();
        let mut st = receiver(std::slice::from_ref(recv), "extend")?;
        let data = st.data.clone();
        let mut d = data.borrow_mut();
        let maxlen = st.maxlen();
        let mut taken = false;
        let ended = loop {
            if trimmed.len() == TRIMMED {
                break None;
            }
            let Some(next) = interp.quiet_step(it) else {
                break Some(false);
            };
            let Some(v) = next else {
                break Some(true);
            };
            taken = true;
            d.push(v);
            if maxlen.is_some_and(|m| d.len() - st.head() > m) {
                let old = popleft_locked(&mut st, &mut d)?;
                // (One whose end runs code goes now, as the deque stands.)
                let last = !crate::seqiter::dies_quietly(&old);
                trimmed.push(old);
                if last {
                    break None;
                }
            }
        };
        if taken {
            st.bump_state();
        }
        drop(d);
        drop(st);
        // (In the order that they left.)
        drop(trimmed);
        if let Some(ended) = ended {
            return Ok(ended);
        }
    }
}

/// `_extend_method(fallback, left)`: a deque's `extend` (or
/// `extendleft`), which takes a list or tuple in at once (see
/// [`deque_extend_items`]) and calls the Python function `fallback` with
/// the same arguments for anything else.
fn deque_extend_method(args: &[Object]) -> Result<Object, RuntimeError> {
    let [fallback, left] = args else {
        return Err(type_error("_extend_method() takes a fallback and a side"));
    };
    let (fallback, left) = (fallback.clone(), left.is_truthy());
    let name = if left { "extendleft" } else { "extend" };
    let b = Rc::new(BuiltinFn {
        name,
        binds_instance: true,
        call: Box::new(move |a: &[Object]| {
            if let [recv, src @ (Object::List(_) | Object::Tuple(_))] = a {
                if let Some(trimmed) = deque_extend_fast(recv, src, left) {
                    drop(trimmed);
                    return Ok(Object::None);
                }
                let side = Object::Bool(left);
                if let Object::Bool(true) = deque_extend_items(&[recv.clone(), src.clone(), side])?
                {
                    return Ok(Object::None);
                }
            }
            // A range of a few items (`deque(range(10), maxlen=12)`, whose
            // `__init__` extends with it): its items read by a cursor that
            // runs no code and can't fail midway, then taken in at once
            // like a tuple's. (A longer one steps below, so a bounded
            // deque never holds a source's worth.)
            if let [recv @ Object::Instance(_), src @ Object::Range(_)] = a {
                const AT_ONCE: usize = 1024;
                if let Ok(mut cur) = src.make_iter() {
                    let mut items = Vec::new();
                    while items.len() <= AT_ONCE {
                        match cur.pure_next() {
                            Some(v) => items.push(v),
                            None => break,
                        }
                    }
                    if items.len() <= AT_ONCE && cur.plain_at_end() {
                        let items = Object::new_tuple(items);
                        let side = Object::Bool(left);
                        if let Object::Bool(true) =
                            deque_extend_items(&[recv.clone(), items, side])?
                        {
                            return Ok(Object::None);
                        }
                    }
                }
            }
            // (Another source whose items are read with no code run, taken
            // in at once likewise.)
            if let [recv @ Object::Instance(_), src] = a {
                if let Some(items) = crate::seqiter::source_items(src) {
                    let side = Object::Bool(left);
                    let items = Object::new_tuple(items);
                    if let Object::Bool(true) = deque_extend_items(&[recv.clone(), items, side])? {
                        return Ok(Object::None);
                    }
                }
            }
            let interp = crate::builtins::reentrant_interp()?;
            let globals = interp.builtins_dict();
            // Any other iterable (a generator, a range, a dict's keys):
            // stepped here, each item appended as the deque's own `append`
            // takes it, so an error midway leaves the items before it in
            // place. (A deque extending itself iterates a snapshot, which
            // the Python method takes.)
            if let [recv @ Object::Instance(_), src] = a {
                if !src.is_same(recv) {
                    let step = if left { deque_appendleft } else { deque_append };
                    // (The receiver's own check first, before the source
                    // is asked for an iterator.)
                    drop(receiver(std::slice::from_ref(recv), name)?);
                    let it = interp.make_iter(src, &globals)?;
                    // (A deque that holds nothing: the iterator stepped to
                    // its end.)
                    let bound = receiver(std::slice::from_ref(recv), name)?.maxlen();
                    if bound == Some(0) {
                        interp.exhaust(&it, &globals)?;
                        return Ok(Object::None);
                    }
                    loop {
                        if !left && deque_take_quietly(interp, recv, &it)? {
                            return Ok(Object::None);
                        }
                        // (An adapter's calls in a row, each result appended
                        // before the next one.)
                        let item = if bound.is_none() {
                            let mut failed = None;
                            let item = interp.iter_next_into(&it, &globals, &mut |x| {
                                failed = step(&[recv.clone(), x]).err();
                                failed.as_ref().map(|_| Object::None)
                            })?;
                            if let Some(e) = failed {
                                return Err(e);
                            }
                            item
                        } else {
                            interp.iter_next(&it, &globals)?
                        };
                        let Some(item) = item else {
                            return Ok(Object::None);
                        };
                        step(&[recv.clone(), item])?;
                        // (A generator's other items go in from its own
                        // resume: the first one's `append` has told any
                        // iterator over the deque that it changed.)
                        let Object::Generator(g) = &it else {
                            continue;
                        };
                        if left || bound.is_some() || crate::gil::free_threading_enabled() {
                            continue;
                        }
                        let data = receiver(std::slice::from_ref(recv), name)?.data.clone();
                        let r = interp.gen_collect_into(g, &data);
                        receiver(std::slice::from_ref(recv), name)?.bump_state();
                        r?;
                        return Ok(Object::None);
                    }
                }
            }
            interp.call(&fallback, a, &[], &globals)
        }),
        call_kw: None,
    });
    // A list's or tuple's items over the deque's unguarded parts run no
    // code: compiled callers take that half in place.
    let leaf: crate::leaf_builtins::Fast = if left {
        deque_extendleft_leaf
    } else {
        deque_extend_leaf
    };
    crate::leaf_builtins::register_fast(&b, leaf);
    Ok(Object::Builtin(b))
}

/// `d.extend(xs)` of a list or tuple, [`deque_extend_fast`]'s.
fn deque_extend_leaf(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    deque_extend_half(args, false)
}

/// `d.extendleft(xs)` of a list or tuple, [`deque_extend_fast`]'s.
fn deque_extendleft_leaf(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    deque_extend_half(args, true)
}

fn deque_extend_half(args: &[Object], left: bool) -> Option<Result<Object, RuntimeError>> {
    let [recv, src @ (Object::List(_) | Object::Tuple(_))] = args else {
        return None;
    };
    drop(deque_extend_fast(recv, src, left)?);
    Some(Ok(Object::None))
}

pub(crate) fn deque_append(args: &[Object]) -> Result<Object, RuntimeError> {
    if let [recv, x] = args {
        if let Some(v) = fast_op(OP_APPEND, recv, Some(x)) {
            return Ok(v);
        }
    }
    let mut st = receiver(args, "append")?;
    let x = match args {
        [_, x] => x.clone(),
        [_] => {
            return Err(type_error(
                "deque.append() takes exactly one argument (0 given)",
            ))
        }
        _ => {
            return Err(type_error(format!(
                "deque.append() takes exactly one argument ({} given)",
                args.len() - 1
            )))
        }
    };
    let data = st.data.clone();
    let trimmed;
    {
        let mut d = data.borrow_mut();
        st.bump_state();
        d.push(x);
        trimmed = match st.maxlen() {
            Some(m) if d.len() - st.head() > m => Some(popleft_locked(&mut st, &mut d)?),
            _ => None,
        };
    }
    drop(st);
    drop(trimmed);
    Ok(Object::None)
}

fn deque_appendleft(args: &[Object]) -> Result<Object, RuntimeError> {
    if let [recv, x] = args {
        if let Some(v) = fast_op(OP_APPENDLEFT, recv, Some(x)) {
            return Ok(v);
        }
    }
    let mut st = receiver(args, "appendleft")?;
    let x = match args {
        [_, x] => x.clone(),
        _ => {
            return Err(type_error(format!(
                "deque.appendleft() takes exactly one argument ({} given)",
                args.len().saturating_sub(1)
            )))
        }
    };
    let data = st.data.clone();
    let trimmed;
    {
        let mut d = data.borrow_mut();
        st.bump_state();
        let mut h = st.head();
        if h == 0 {
            h = std::cmp::max(8, d.len() / 2);
            grow_front(&mut d, h);
        }
        h -= 1;
        d[h] = x;
        st.set_head(h);
        trimmed = match st.maxlen() {
            Some(m) if d.len() - h > m => d.pop(),
            _ => None,
        };
    }
    drop(st);
    drop(trimmed);
    Ok(Object::None)
}

fn deque_pop(args: &[Object]) -> Result<Object, RuntimeError> {
    if let [recv] = args {
        if let Some(v) = fast_op(OP_POP, recv, None) {
            return Ok(v);
        }
    }
    let mut st = receiver(args, "pop")?;
    if args.len() != 1 {
        return Err(type_error(format!(
            "deque.pop() takes no arguments ({} given)",
            args.len() - 1
        )));
    }
    let data = st.data.clone();
    let mut d = data.borrow_mut();
    let h = st.head();
    if d.len() <= h {
        return Err(index_error("pop from an empty deque"));
    }
    st.bump_state();
    let x = d.pop().expect("len checked");
    if d.len() == h && h != 0 {
        d.clear();
        st.set_head(0);
    }
    Ok(x)
}

fn deque_popleft(args: &[Object]) -> Result<Object, RuntimeError> {
    if let [recv] = args {
        if let Some(v) = fast_op(OP_POPLEFT, recv, None) {
            return Ok(v);
        }
    }
    let mut st = receiver(args, "popleft")?;
    if args.len() != 1 {
        return Err(type_error(format!(
            "deque.popleft() takes no arguments ({} given)",
            args.len() - 1
        )));
    }
    let data = st.data.clone();
    let mut d = data.borrow_mut();
    popleft_locked(&mut st, &mut d)
}

fn deque_len(args: &[Object]) -> Result<Object, RuntimeError> {
    if let [recv] = args {
        if let Some(v) = fast_op(OP_LEN, recv, None) {
            return Ok(v);
        }
    }
    let st = receiver(args, "__len__")?;
    if args.len() != 1 {
        return Err(type_error("deque.__len__() takes no arguments"));
    }
    let d = st.data.borrow();
    Ok(Object::Int(d.len().saturating_sub(st.head()) as i64))
}

fn deque_bool(args: &[Object]) -> Result<Object, RuntimeError> {
    if let [recv] = args {
        if let Some(v) = fast_op(OP_BOOL, recv, None) {
            return Ok(v);
        }
    }
    let st = receiver(args, "__bool__")?;
    if args.len() != 1 {
        return Err(type_error("deque.__bool__() takes no arguments"));
    }
    let d = st.data.borrow();
    Ok(Object::Bool(d.len() > st.head()))
}

fn deque_getitem(args: &[Object]) -> Result<Object, RuntimeError> {
    if let [recv, index] = args {
        if let Some(v) = fast_op(OP_GETITEM, recv, Some(index)) {
            return Ok(v);
        }
    }
    let [_, index] = args else {
        receiver(args, "__getitem__")?;
        return Err(type_error("deque.__getitem__() takes one argument"));
    };
    let mut index = crate::builtins::coerce_index_object(index)?
        .as_i64()
        .ok_or_else(|| index_error("deque index out of range"))?;
    let st = receiver(args, "__getitem__")?;
    let d = st.data.borrow();
    let h = st.head();
    let n = d.len().saturating_sub(h) as i64;
    if index < 0 {
        index += n;
    }
    if index < 0 || index >= n {
        return Err(index_error("deque index out of range"));
    }
    Ok(d[h + index as usize].clone())
}

fn deque_rotate(args: &[Object]) -> Result<Object, RuntimeError> {
    let n = match args {
        [_] => 1,
        [_, n] => crate::builtins::coerce_index_i64(n)?,
        _ => {
            receiver(args, "rotate")?;
            return Err(type_error("deque.rotate() takes at most one argument"));
        }
    };
    // The unguarded parts, found in one pass over the slots (see
    // `fast_parts`); the guarded ones otherwise.
    if let Some(mut f) = fast_parts(args) {
        let h = f.head();
        if let Some(h) = rotate_in(f.d, h, n) {
            f.bump_state();
            f.set_head(h);
        }
        return Ok(Object::None);
    }
    let mut st = receiver(args, "rotate")?;
    let data = st.data.clone();
    let mut d = data.borrow_mut();
    let h = st.head();
    if let Some(h) = rotate_in(&mut d, h, n) {
        st.bump_state();
        st.set_head(h);
    }
    Ok(Object::None)
}

/// Rotate the deque whose items are `d[h..]` right by `n`: the new head,
/// or `None` when there was nothing to move (fewer than two items; the
/// state counter moves only otherwise, though a whole turn changes
/// nothing).
fn rotate_in(d: &mut Vec<Object>, h: usize, n: i64) -> Option<usize> {
    let mut h = h.min(d.len());
    let len = d.len() - h;
    if len <= 1 {
        return None;
    }
    let right = n.rem_euclid(len as i64) as usize;
    if right == 0 {
        return Some(h);
    }
    if right <= len / 2 {
        if h < right {
            // (Room for as many items again as the deque holds, so the
            // next rotations find it there: a gap the size of one rotation
            // moved the whole deque on every other call.)
            let slack = right.max(len).max(8);
            grow_front(d, slack);
            h += slack;
        }
        let end = d.len();
        // SAFETY: the last `right` items move, as one block, to the slots
        // just before the head, which hold `None` (nothing to release), and
        // the vector then ends before their old places. The two ranges lie
        // on either side of the middle of the items.
        unsafe {
            let base = d.as_mut_ptr();
            d.set_len(end - right);
            std::ptr::copy_nonoverlapping(base.add(end - right), base.add(h - right), right);
        }
        Some(h - right)
    } else {
        let left = len - right;
        // (The first `left` items trade places, as one block, with free
        // slots added at the end.)
        let end = d.len();
        d.reserve(left);
        // SAFETY: the first `left` items move, as one block, to the room
        // just reserved past the end, and `None` is written over their old
        // places before the vector takes the new ones in.
        unsafe {
            let base = d.as_mut_ptr();
            std::ptr::copy_nonoverlapping(base.add(h), base.add(end), left);
            for i in h..h + left {
                base.add(i).write(Object::None);
            }
            d.set_len(end + left);
        }
        h += left;
        if h >= 32 && h * 2 >= d.len() {
            d.drain(..h);
            h = 0;
        }
        Some(h)
    }
}

/// `iter(d)` / `reversed(d)`: a fresh `_deque_iterator` (or reverse
/// iterator) over `d` at index 0, snapshotting the mutation counter,
/// exactly what the iterator classes' `__init__` builds, but with no
/// Python code running. The classes come from the deque class's
/// `_iter_types` pair (set by `_collections.py`), so a subclass and each
/// copy of the module use their own.
fn deque_make_iter(args: &[Object], reverse: bool) -> Result<Object, RuntimeError> {
    let method = if reverse { "__reversed__" } else { "__iter__" };
    let state = {
        let st = receiver(args, method)?;
        st.slots
            .get_hinted(SLOT_STATE, &names().state)
            .cloned()
            .unwrap_or(Object::Int(0))
    };
    let [recv @ Object::Instance(inst)] = args else {
        return Err(type_error(format!(
            "deque.{method}() takes no arguments ({} given)",
            args.len().saturating_sub(1)
        )));
    };
    // (The class's iterator types, remembered for the class version last
    // asked about: its `_iter_types` pair.)
    let ver = inst.cls_raw().attr_version.get();
    let memo = ITER_TYPES.with(|m| match &*m.borrow() {
        Some((v, types, whole)) if *v == ver => {
            let at = usize::from(reverse);
            Some((types[at].clone(), whole[at]))
        }
        _ => None,
    });
    // The iterator classes' slot order (see `deque_next_fast`): written
    // whole where the class lays exactly those slots out, by name
    // otherwise.
    const SLOTS: [&str; 3] = ["_deq", "_index", "_deq_state"];
    let lays_whole = |cls: &crate::types::TypeObject| {
        cls.own_slot_layout().is_some_and(|layout| {
            layout.len() == SLOTS.len()
                && layout
                    .iter()
                    .zip(SLOTS)
                    .all(|(k, n)| matches!(&k.0, Object::Str(s) if s.as_ref() == n))
        })
    };
    let (it_cls, whole) = match memo {
        Some(hit) => hit,
        None => match inst.cls().lookup("_iter_types") {
            Some(Object::Tuple(types)) => match (types.first(), types.get(1)) {
                (Some(Object::Type(f)), Some(Object::Type(r))) => {
                    let pair = [f.clone(), r.clone()];
                    let whole = [lays_whole(f), lays_whole(r)];
                    let at = usize::from(reverse);
                    let hit = (pair[at].clone(), whole[at]);
                    ITER_TYPES.with(|m| *m.borrow_mut() = Some((ver, pair, whole)));
                    hit
                }
                _ => return Err(type_error("deque iterator types are not set")),
            },
            _ => return Err(type_error("deque iterator types are not set")),
        },
    };
    if let Some(layout) = it_cls.own_slot_layout().filter(|_| whole) {
        let values = [recv.clone(), Object::Int(0), state];
        let slots = crate::types::SlotStorage::from_layout_array(layout.clone(), values);
        let obj = Object::Instance(Rc::new(crate::types::PyInstance::with_slots(it_cls, slots)));
        crate::gc_trace::track(&obj);
        return Ok(obj);
    }
    let it = crate::types::PyInstance::new_deferred(it_cls);
    it.slot_set("_deq", recv.clone());
    it.slot_set("_index", Object::Int(0));
    it.slot_set("_deq_state", state);
    Ok(Object::Instance(it))
}

thread_local! {
    /// The deque class version last asked for its iterator types, and
    /// that class's `_iter_types` pair (forward, reverse).
    #[allow(clippy::type_complexity)]
    /// (With whether each lays out exactly the slots `deque_make_iter`
    /// writes whole: a class's slots are fixed when it's made.)
    static ITER_TYPES: std::cell::RefCell<
        Option<(u64, [Rc<crate::types::TypeObject>; 2], [bool; 2])>,
    > = const { std::cell::RefCell::new(None) };
}

fn deque_iter(args: &[Object]) -> Result<Object, RuntimeError> {
    deque_make_iter(args, false)
}

fn deque_reversed(args: &[Object]) -> Result<Object, RuntimeError> {
    deque_make_iter(args, true)
}

fn deque_iterator_index(args: &[Object]) -> Result<Object, RuntimeError> {
    receiver(args, "__iter__")?;
    let [_, index] = args else {
        return Err(type_error("deque iterator requires a deque and an index"));
    };
    let index = crate::builtins::coerce_index_i64(index)?.max(0) as usize;
    let st = receiver(args, "__iter__")?;
    let d = st.data.borrow();
    Ok(Object::Int(
        index.min(d.len().saturating_sub(st.head())) as i64
    ))
}

fn deque_iterator_next(args: &[Object]) -> Result<Object, RuntimeError> {
    deque_next(args, false)
}

fn deque_reverse_iterator_next(args: &[Object]) -> Result<Object, RuntimeError> {
    deque_next(args, true)
}

// The iterator classes' slot positions as their `__init__` assigns them
// (hints, like the deque's own).
const IT_DEQ: usize = 0;
const IT_INDEX: usize = 1;
const IT_STATE: usize = 2;

/// [`deque_next`]'s common case over unguarded views (see
/// [`fast_parts`]): a live iterator over an unmutated deque with an item
/// left. `None` (nothing touched) leaves every other case to the full
/// body.
#[inline(always)]
fn deque_next_fast(iterator: &crate::types::PyInstance, reverse: bool) -> Option<Object> {
    // SAFETY: no guard is live on the cells (`peek`/`peek_mut` check), no
    // Python runs before the last use, and the iterator and its deque are
    // distinct objects.
    let its = unsafe { iterator.slots.peek_mut() }?;
    let n = names();
    let [deque, index, it_state] =
        its.leading_memo_mut(&ITER_LAYOUT, [&n.deq, &n.index, &n.deq_state])?;
    let Object::Instance(deque) = deque else {
        return None;
    };
    // The deque lives while the iterator's slot holds it (unchanged here).
    let deque: *const crate::types::PyInstance = Rc::as_ptr(deque);
    let Object::Int(i) = index else {
        return None;
    };
    // SAFETY: as above.
    let ds = unsafe { (*deque).slots.peek() }?;
    let [data, head, _, state] =
        ds.leading_memo(&DEQUE_LAYOUT, [&n.data, &n.head, &n.maxlen, &n.state])?;
    let Object::List(data) = data else {
        return None;
    };
    // The counters are plain ints (any other value takes the full body).
    match (state, &*it_state) {
        (Object::Int(a), Object::Int(b)) if a == b => {}
        _ => return None,
    }
    let h = match *head {
        Object::Int(h) if h >= 0 => h as usize,
        _ => 0,
    };
    // SAFETY: as above.
    let d = unsafe { data.peek() }?;
    let h = h.min(d.len());
    let index = *i;
    if index < 0 || index as usize >= d.len() - h {
        return None;
    }
    let slot = if reverse {
        d.len() - 1 - index as usize
    } else {
        h + index as usize
    };
    let v = d[slot].clone();
    *i = index + 1;
    Some(v)
}

/// [`deque_next_fast`]'s forward step for compiled loops, over the two
/// remembered layouts alone: `None`, nothing touched, for an iterator of
/// any other class or for any other case (the caller's general step asks
/// again).
#[inline(always)]
pub(crate) fn deque_loop_step(it: &crate::types::PyInstance) -> Option<Object> {
    use std::sync::atomic::Ordering::Relaxed;
    let ver = it.cls_raw().attr_version.get();
    if ver == 0 || ver != NATIVE_NEXT_VER.load(Relaxed) {
        return None;
    }
    // SAFETY: as `deque_next_fast`'s.
    unsafe {
        let its = it.slots.peek_mut()?;
        let [Object::Instance(deque), Object::Int(index), Object::Int(seen)] =
            its.leading_memo_raw_mut(&ITER_LAYOUT)?
        else {
            return None;
        };
        let ds = deque.slots.peek()?;
        let [Object::List(data), Object::Int(head), _, Object::Int(state)] =
            ds.leading_memo_raw(&DEQUE_LAYOUT)?
        else {
            return None;
        };
        if state != seen || *head < 0 || *index < 0 {
            return None;
        }
        let v = crate::clone_hot(data.peek()?.get(head.wrapping_add(*index) as usize)?);
        *index += 1;
        Some(v)
    }
}

/// The deque iterators' native `__next__` builtins (their addresses), for
/// [`deque_iter_rest`]'s check.
static ITER_NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static RITER_NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The version token of the class last found to keep the forward deque
/// iterator's native `__next__`, and those of the last few found not to,
/// in turn (instance iterators of several classes take turns: a
/// `DictReader` and the `csv.reader` it steps); see [`NATIVE_ITER_VER`].
static NATIVE_NEXT_VER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// [`NATIVE_NEXT_VER`] of the reverse iterator's class.
static NATIVE_REV_NEXT_VER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FOREIGN_NEXT_VER: [std::sync::atomic::AtomicU64; 4] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 4];
static FOREIGN_NEXT_TURN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether `ver` is one of the classes remembered not to step natively
/// (or no version at all, which nothing remembers).
#[inline(always)]
fn foreign_next(ver: u64) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    ver == 0 || FOREIGN_NEXT_VER.iter().any(|f| f.load(Relaxed) == ver)
}

#[cold]
#[inline(never)]
fn steps_natively_slow(cls: &crate::types::TypeObject, ver: u64) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let next = match cls.lookup("__next__") {
        Some(Object::Builtin(b)) => Rc::as_ptr(&b) as usize,
        _ => 0,
    };
    let ok = next != 0 && next == ITER_NEXT.load(Relaxed);
    if next != 0 && next == RITER_NEXT.load(Relaxed) {
        NATIVE_REV_NEXT_VER.store(ver, Relaxed);
    }
    if ok {
        NATIVE_NEXT_VER.store(ver, Relaxed);
    } else {
        let turn = FOREIGN_NEXT_TURN.fetch_add(1, Relaxed) % FOREIGN_NEXT_VER.len();
        FOREIGN_NEXT_VER[turn].store(ver, Relaxed);
    }
    ok
}

/// Whether `it` is a deque's forward iterator whose class keeps the native
/// `__next__` (what [`deque_for_step`] steps).
#[inline]
pub(crate) fn is_deque_iter(it: &crate::types::PyInstance) -> bool {
    let cls = it.cls_raw();
    let ver = cls.attr_version.get();
    ver == NATIVE_NEXT_VER.load(std::sync::atomic::Ordering::Relaxed)
        || !(foreign_next(ver)
            || crate::gil::free_threading_enabled()
            || !steps_natively_slow(cls, ver))
}

/// Whether `it` is a deque's reverse iterator whose class keeps the native
/// `__next__`, once [`is_deque_iter`] has looked at it.
#[inline]
fn is_deque_rev_iter(it: &crate::types::PyInstance) -> bool {
    let ver = it.cls_raw().attr_version.get();
    ver != 0 && ver == NATIVE_REV_NEXT_VER.load(std::sync::atomic::Ordering::Relaxed)
}

/// One step of a `for` loop over an instance iterator, where it is a
/// deque's.
pub(crate) enum DequeStep {
    /// The next item, the iterator stepped past it.
    Item(Object),
    /// The end of an unchanged deque (nothing touched: the loop lets the
    /// iterator go).
    End,
    /// Not a deque's iterator, or a step for its full `__next__`
    /// (a deque changed since the iterator was made, a guarded cell).
    Other,
}

/// A `for` loop's step over `it` in compiled code: a deque iterator's (either
/// way round) next item or its end, read in place (see [`deque_next_fast`]), when its
/// class keeps the native `__next__` (remembered for the class last asked
/// about).
#[inline]
pub(crate) fn deque_for_step(it: &crate::types::PyInstance) -> DequeStep {
    if let Some(v) = deque_loop_step(it) {
        return DequeStep::Item(v);
    }
    let reverse = !is_deque_iter(it);
    if reverse && !is_deque_rev_iter(it) {
        return DequeStep::Other;
    }
    match deque_next_fast(it, reverse) {
        Some(v) => DequeStep::Item(v),
        None if deque_iter_at_end(it) => DequeStep::End,
        None => DequeStep::Other,
    }
}

/// Whether the deque iterator `it` is at the end of a deque
/// unchanged since it was made (its next step raises `StopIteration`).
#[inline(never)]
fn deque_iter_at_end(it: &crate::types::PyInstance) -> bool {
    let at_end = || -> Option<bool> {
        // SAFETY: as in `deque_next_fast`: no guard is live on the cells,
        // and nothing runs code before the views end with this call.
        let its = unsafe { it.slots.peek() }?;
        let n = names();
        let [deque, index, it_state] =
            its.leading_memo(&ITER_LAYOUT, [&n.deq, &n.index, &n.deq_state])?;
        let (Object::Instance(deque), Object::Int(i)) = (deque, index) else {
            return None;
        };
        // SAFETY: as above.
        let ds = unsafe { deque.slots.peek() }?;
        let [data, head, _, state] =
            ds.leading_memo(&DEQUE_LAYOUT, [&n.data, &n.head, &n.maxlen, &n.state])?;
        let Object::List(data) = data else {
            return None;
        };
        match (state, it_state) {
            (Object::Int(a), Object::Int(b)) if a == b => {}
            _ => return None,
        }
        let h = match *head {
            Object::Int(h) if h >= 0 => h as usize,
            _ => 0,
        };
        // SAFETY: as above.
        let d = unsafe { data.peek() }?;
        let left = d.len() - h.min(d.len());
        Some(*i >= 0 && *i as usize >= left)
    };
    at_end() == Some(true)
}

/// Whether `it` is a deque's forward iterator, its class keeping the native
/// `__next__`, at the end of a deque unchanged since it was made.
#[cfg(feature = "jit")]
pub(crate) fn deque_ended(it: &crate::types::PyInstance) -> bool {
    is_deque_iter(it) && deque_iter_at_end(it)
}

/// The rest of a deque iterator's items at once (`list(dq)`), when its
/// class keeps the native `__next__` and the deque is unchanged since the
/// iterator was made: the items in order (reversed for `reversed(dq)`'s),
/// the iterator moved to its end as stepping it would leave it. `None`,
/// nothing changed, for anything else.
pub(crate) fn deque_iter_rest(iterator: &crate::types::PyInstance) -> Option<Vec<Object>> {
    deque_iter_take(iterator, usize::MAX, true)
}

/// The items [`deque_iter_rest`] gives, at most `limit` of them, with the
/// iterator left where it is.
pub(crate) fn deque_iter_left(
    iterator: &crate::types::PyInstance,
    limit: usize,
) -> Option<Vec<Object>> {
    deque_iter_take(iterator, limit, false)
}

fn deque_iter_take(
    iterator: &crate::types::PyInstance,
    limit: usize,
    step: bool,
) -> Option<Vec<Object>> {
    use std::sync::atomic::Ordering;
    // SAFETY: as in `deque_next_fast`: no guard is live on the cells, no
    // Python runs before the last use, and the two objects are distinct.
    // (The layout first: any other iterator's fails it at once, ahead of
    // the class lookup.)
    let its = unsafe { iterator.slots.peek_mut() }?;
    let n = names();
    let [deque, index, it_state] =
        its.leading_memo_mut(&ITER_LAYOUT, [&n.deq, &n.index, &n.deq_state])?;
    let reverse = match iterator.cls_raw().lookup("__next__") {
        Some(Object::Builtin(b)) => {
            let p = Rc::as_ptr(&b) as usize;
            if p == ITER_NEXT.load(Ordering::Relaxed) {
                false
            } else if p == RITER_NEXT.load(Ordering::Relaxed) {
                true
            } else {
                return None;
            }
        }
        _ => return None,
    };
    let Object::Instance(deque) = deque else {
        return None;
    };
    let deque: *const crate::types::PyInstance = Rc::as_ptr(deque);
    let Object::Int(i) = index else {
        return None;
    };
    // SAFETY: as above.
    let ds = unsafe { (*deque).slots.peek() }?;
    let [data, head, _, state] =
        ds.leading_memo(&DEQUE_LAYOUT, [&n.data, &n.head, &n.maxlen, &n.state])?;
    let Object::List(data) = data else {
        return None;
    };
    match (state, &*it_state) {
        (Object::Int(a), Object::Int(b)) if a == b => {}
        _ => return None,
    }
    let h = match *head {
        Object::Int(h) if h >= 0 => h as usize,
        _ => 0,
    };
    // SAFETY: as above.
    let d = unsafe { data.peek() }?;
    let h = h.min(d.len());
    let total = d.len() - h;
    let at = usize::try_from(*i).ok()?;
    if at > total {
        return None;
    }
    let end = at.saturating_add(limit).min(total);
    let out = if reverse {
        (at..end).map(|k| d[d.len() - 1 - k].clone()).collect()
    } else {
        d[h + at..h + end].to_vec()
    };
    if step {
        *i = end as i64;
    }
    Some(out)
}

/// A deque iterator's `__next__` leaf half: the next item read in place
/// while the deque is unchanged (see [`deque_next_fast`]). `None` (the
/// end, a change, or anything unusual) for the full body.
fn deque_iterator_next_leaf(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Instance(it)] = args else {
        return None;
    };
    deque_next_fast(it, false).map(Ok)
}

/// [`deque_iterator_next_leaf`] for `reversed(deque)`'s iterator.
fn deque_reverse_iterator_next_leaf(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Instance(it)] = args else {
        return None;
    };
    deque_next_fast(it, true).map(Ok)
}

fn deque_next(args: &[Object], reverse: bool) -> Result<Object, RuntimeError> {
    let [Object::Instance(iterator)] = args else {
        return Err(type_error("deque iterator __next__ requires one iterator"));
    };
    if let Some(v) = fast_op(if reverse { OP_RNEXT } else { OP_NEXT }, &args[0], None) {
        return Ok(v);
    }
    let (deque, index, it_state) = {
        let s = iterator.slots.borrow();
        let deque = match s.get_hinted(IT_DEQ, "_deq") {
            Some(Object::Instance(deque)) => deque.clone(),
            Some(Object::None) => return Err(stop_iteration()),
            _ => return Err(type_error("deque iterator expected")),
        };
        (
            deque,
            s.get_hinted(IT_INDEX, &names().index)
                .and_then(Object::as_i64),
            s.get_hinted(IT_STATE, &names().deq_state)
                .and_then(Object::as_i64),
        )
    };
    let (data, h, state) = {
        let s = deque.slots.borrow();
        let Some(Object::List(data)) = s.get_hinted(SLOT_DATA, "_data") else {
            return Err(type_error("deque expected"));
        };
        (
            data.clone(),
            head_of(&s),
            s.get_hinted(SLOT_STATE, "_state").and_then(Object::as_i64),
        )
    };
    // Serialize the state check, cursor advance, and item read with deque
    // end operations, including simultaneous next() calls under gil=0.
    // The local deque reference outlives the guard, so clearing _deq can't
    // finalize its items while the backing list is borrowed.
    let d = data.borrow();
    if state != it_state {
        iterator.slot_set("_deq", Object::None);
        return Err(runtime_error("deque mutated during iteration"));
    }
    let h = h.min(d.len());
    let index = index.ok_or_else(|| type_error("invalid deque iterator index"))?;
    if index < 0 || index as usize >= d.len() - h {
        iterator.slot_set("_deq", Object::None);
        return Err(stop_iteration());
    }
    let advanced = match iterator
        .slots
        .borrow_mut()
        .get_hinted_mut(IT_INDEX, "_index")
    {
        Some(slot) => {
            *slot = Object::Int(index + 1);
            true
        }
        None => false,
    };
    if !advanced {
        iterator.slot_set("_index", Object::Int(index + 1));
    }
    let slot = if reverse {
        d.len() - 1 - index as usize
    } else {
        h + index as usize
    };
    Ok(d[slot].clone())
}

// Only exact integer indices keep these calls within the leaf contract.
// __index__ on another object must run after publishing the caller's frame.
fn deque_getitem_leaf(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    match args {
        [_, Object::Int(_) | Object::Long(_) | Object::Bool(_)] => Some(deque_getitem(args)),
        _ => None,
    }
}

fn deque_rotate_leaf(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    match args {
        [_] | [_, Object::Int(_) | Object::Long(_) | Object::Bool(_)] => Some(deque_rotate(args)),
        _ => None,
    }
}

// ---------------------------------------------------------------------
// `_tuplegetter`: the named tuple field descriptor.

/// [`crate::types::TypeObject::collections_kind`] of the `_tuplegetter` class:
/// the attribute paths read a named tuple field through one of its
/// instances as a native tuple index (see [`tuplegetter_read`]).
pub(crate) const DESCR_TUPLEGETTER: u8 = 1;

/// The descriptor's field index lives in a slot whose name isn't an
/// identifier: no Python code can reach (or rebind) it, so the index is
/// fixed for the descriptor's life, as in CPython's C struct, and the
/// attribute caches may remember it.
const TG_INDEX: &str = "<index>";

/// The field index of `desc` when it is an instance of a `_tuplegetter`
/// class.
#[inline]
pub(crate) fn tuplegetter_index(desc: &crate::types::PyInstance) -> Option<usize> {
    if desc.cls_raw().collections_kind.get() != DESCR_TUPLEGETTER {
        return None;
    }
    let slots = desc.slots.try_borrow().ok()?;
    match slots.get_hinted(0, TG_INDEX)? {
        Object::Int(i) => usize::try_from(*i).ok(),
        _ => None,
    }
}

/// The field `desc` (a `_tuplegetter`) reads from the tuple-subclass
/// instance `recv`, when it is in range (anything else is the Python
/// `__get__`'s to raise).
#[inline]
pub(crate) fn tuplegetter_read(
    desc: &crate::types::PyInstance,
    recv: &crate::types::PyInstance,
) -> Option<Object> {
    let index = tuplegetter_index(desc)?;
    match recv.native.get()? {
        Object::Tuple(t) => t.get(index).cloned(),
        _ => None,
    }
}

/// `install_tuplegetter(cls)`: mark the `_tuplegetter` class (exactly; a
/// subclass is never marked) for the native attribute paths.
fn install_tuplegetter(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Type(cls)] = args else {
        return Err(type_error("install_tuplegetter() expects a class"));
    };
    cls.collections_kind.set(DESCR_TUPLEGETTER);
    Ok(Object::None)
}

/// `tuplegetter_init(desc, index)`: record the field index, once.
fn tuplegetter_init(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Instance(desc), index] = args else {
        return Err(type_error(
            "tuplegetter_init() expects a descriptor and an index",
        ));
    };
    let index = crate::builtins::coerce_index_i64(index)?;
    if desc.slot_get(TG_INDEX).is_some() {
        return Err(type_error("_tuplegetter index is already set"));
    }
    desc.slot_set(TG_INDEX, Object::Int(index));
    Ok(Object::None)
}

fn tg_index(desc: &Object) -> Result<i64, RuntimeError> {
    match desc {
        Object::Instance(d) => match d.slot_get(TG_INDEX) {
            Some(Object::Int(i)) => Ok(i),
            _ => Err(type_error("uninitialized _tuplegetter")),
        },
        _ => Err(type_error("_tuplegetter expected")),
    }
}

/// `tuplegetter_index(desc)`: the field index (for `__reduce__`).
fn tuplegetter_index_builtin(args: &[Object]) -> Result<Object, RuntimeError> {
    let [desc] = args else {
        return Err(type_error("tuplegetter_index() expects a descriptor"));
    };
    tg_index(desc).map(Object::Int)
}

/// `_tuplegetter.__get__(self, obj, type=None)`, as CPython's
/// `tuplegetter_descr_get`: the descriptor itself through the class, the
/// field through a tuple, and an error otherwise.
fn tuplegetter_get(args: &[Object]) -> Result<Object, RuntimeError> {
    let (desc, obj) = match args {
        [desc, obj] | [desc, obj, _] => (desc, obj),
        _ => return Err(type_error("__get__ expected 1 or 2 arguments")),
    };
    let index = tg_index(desc)?;
    let tuple = match obj {
        Object::Tuple(t) => Some(t),
        Object::Instance(i) => match i.native.get() {
            Some(Object::Tuple(t)) => Some(t),
            _ => None,
        },
        _ => None,
    };
    let Some(tuple) = tuple else {
        if matches!(obj, Object::None) {
            return Ok(desc.clone());
        }
        return Err(type_error(format!(
            "descriptor for index '{index}' for tuple subclasses doesn't apply to '{}' object",
            crate::builtins::class_of(obj).name
        )));
    };
    usize::try_from(index)
        .ok()
        .and_then(|i| tuple.get(i).cloned())
        .ok_or_else(|| index_error("tuple index out of range"))
}

// ---------------------------------------------------------------------
// `namedtuple` construction.

/// A registered generated `__new__`: the function (weakly), the code
/// object it was built with (held, so its address names it for the
/// registry's life), and the field count.
type NtNew = (
    crate::sync::Weak<crate::object::PyFunction>,
    Rc<weavepy_compiler::CodeObject>,
    usize,
);

/// The generated `__new__` functions of named tuple classes (see
/// [`namedtuple_new_shape`]).
static NT_NEWS: parking_lot::Mutex<Vec<NtNew>> = parking_lot::Mutex::new(Vec::new());

/// `namedtuple_register(new, nfields)`: `namedtuple()` vouches that `new`
/// is its generated `lambda _cls, f1, …, fn: _tuple_new(_cls, (f1, …, fn))`
/// (with `_tuple_new` bound to `tuple.__new__` in a namespace nothing else
/// holds).
fn namedtuple_register(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Function(f), Object::Int(n)] = args else {
        return Err(type_error(
            "namedtuple_register() expects a function and a count",
        ));
    };
    let n = usize::try_from(*n).map_err(|_| type_error("negative field count"))?;
    let code = f.code();
    let mut reg = NT_NEWS.lock();
    reg.retain(|(w, _, _)| w.strong_count() > 0);
    reg.push((Rc::downgrade(f), code, n));
    Ok(Object::None)
}

/// When `f` is a registered named tuple `__new__`: the address of the code
/// object it was registered with and its field count. A class whose
/// `__new__` is `f` builds `cls(*fields)` as the tuple directly while `f`
/// still runs that code (see `Interpreter::instantiate_named_tuple`).
pub(crate) fn namedtuple_new_shape(f: &Rc<crate::object::PyFunction>) -> Option<(usize, usize)> {
    let reg = NT_NEWS.lock();
    reg.iter()
        .find(|(w, _, _)| std::ptr::eq(w.as_ptr(), Rc::as_ptr(f)) && w.strong_count() > 0)
        .map(|(_, code, n)| (Rc::as_ptr(code) as usize, *n))
}

/// The generated `_make` functions of named tuple classes, with the code
/// each was registered with (see [`namedtuple_replace`]).
static NT_MAKES: parking_lot::Mutex<Vec<NtNew>> = parking_lot::Mutex::new(Vec::new());

/// `namedtuple_register_make(make, nfields)`: `namedtuple()` vouches that
/// `make` is its generated `_make` (`tuple.__new__(cls, iterable)` plus
/// the length check).
fn namedtuple_register_make(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Function(f), Object::Int(n)] = args else {
        return Err(type_error(
            "namedtuple_register_make() expects a function and a count",
        ));
    };
    let n = usize::try_from(*n).map_err(|_| type_error("negative field count"))?;
    let code = f.code();
    let mut reg = NT_MAKES.lock();
    reg.retain(|(w, _, _)| w.strong_count() > 0);
    reg.push((Rc::downgrade(f), code, n));
    Ok(Object::None)
}

/// A named tuple instance of `cls` holding `items`: what
/// `tuple.__new__(cls, items)` builds for a tuple subclass.
///
/// A tuple of atomic values can't close a cycle, so (unless the class has
/// a finalizer) the instance's cycle-collector tracking is deferred until
/// it could hold something else (a `__dict__` or slot store), as for a
/// plain instance; CPython likewise untracks such tuples. The flag says
/// whether it was tracked now.
pub(crate) fn new_named_tuple(
    cls: &Rc<crate::types::TypeObject>,
    items: Vec<Object>,
) -> (Object, bool) {
    let atomic = items.iter().all(Object::is_gc_atomic) && !cls.instances_need_finalize();
    let inst = crate::types::PyInstance::with_native(cls.clone(), Object::new_tuple(items));
    if atomic {
        inst.deferred.set(true);
        return (Object::Instance(Rc::new(inst)), false);
    }
    let inst = Object::Instance(Rc::new(inst));
    crate::gc_trace::track(&inst);
    (inst, true)
}

fn named_tuple_of(cls: &Rc<crate::types::TypeObject>, items: Vec<Object>) -> Object {
    new_named_tuple(cls, items).0
}

/// `namedtuple_make(cls, iterable, nfields)`: the body of a generated
/// `_make` for an exact `tuple` or `list` argument; `None` (nothing done)
/// for any other iterable, which the Python body handles.
fn namedtuple_make(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Type(cls), iterable, Object::Int(n)] = args else {
        return Err(type_error(
            "namedtuple_make() expects a class, an iterable and a count",
        ));
    };
    if !cls.is_subclass_of(&crate::builtin_types::builtin_types().tuple_) {
        return Ok(Object::None);
    }
    let items: Vec<Object> = match iterable {
        Object::Tuple(t) => t.iter().cloned().collect(),
        Object::List(l) => l.borrow().clone(),
        _ => return Ok(Object::None),
    };
    if items.len() as i64 != *n {
        return Err(type_error(format!(
            "Expected {n} arguments, got {}",
            items.len()
        )));
    }
    Ok(named_tuple_of(cls, items))
}

/// `namedtuple_replace(self, kwds, field_names)`: the body of a generated
/// `_replace` (`self._make(map(kwds.pop, field_names, self))`) when
/// `type(self)._make` is still a generated `_make`, each named field
/// popped from `kwds`; `None` (nothing done, `kwds` untouched) otherwise.
/// The caller reports what is left in `kwds`.
fn namedtuple_replace(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Instance(inst), Object::Dict(kwds), Object::Tuple(fields)] = args else {
        return Ok(Object::None);
    };
    let Some(Object::Tuple(values)) = inst.native.get() else {
        return Ok(Object::None);
    };
    if values.len() != fields.len() {
        return Ok(Object::None);
    }
    let cls = inst.cls();
    let Some(Object::ClassMethod(make)) = cls.lookup("_make") else {
        return Ok(Object::None);
    };
    let Object::Function(f) = make.func() else {
        return Ok(Object::None);
    };
    let registered = NT_MAKES.lock().iter().any(|(w, code, n)| {
        std::ptr::eq(w.as_ptr(), Rc::as_ptr(&f))
            && w.strong_count() > 0
            && *n == values.len()
            && Rc::ptr_eq(&f.code(), code)
    });
    if !registered {
        return Ok(Object::None);
    }
    let mut items = Vec::with_capacity(values.len());
    for (name, value) in fields.iter().zip(values.iter()) {
        items.push(match crate::builtins::dict_remove(kwds, name)? {
            Some((_, v)) => v,
            None => value.clone(),
        });
    }
    Ok(named_tuple_of(&cls, items))
}

/// [`namedtuple_replace`]'s leaf half: a `kwds` of `str` keys (as `**kwds`
/// builds it) pops without any Python comparison.
fn namedtuple_replace_leaf(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [_, Object::Dict(kwds), _] = args else {
        return None;
    };
    if !kwds
        .try_borrow()
        .ok()?
        .keys()
        .all(|k| matches!(k.0, Object::Str(_)))
    {
        return None;
    }
    Some(namedtuple_replace(args))
}

// ---------------------------------------------------------------------
// `ChainMap`.

/// `self.maps` of a `ChainMap` (an instance attribute, unless the class
/// makes `maps` something else).
fn chainmap_maps(interp: &mut crate::Interpreter, recv: &Object) -> Result<Object, RuntimeError> {
    if let Object::Instance(inst) = recv {
        if inst.cls_raw().lookup("maps").is_none() {
            if let Some(maps) = inst.attr_get_str("maps") {
                return Ok(maps);
            }
        }
    }
    interp.load_attr_public(recv, "maps")
}

/// The `index`th mapping of `maps` (a list, read live as the Python loop
/// iterates it), or `None` past its end.
fn nth_map(maps: &Object, index: usize) -> Option<Object> {
    match maps {
        Object::List(l) => l.borrow().get(index).cloned(),
        Object::Tuple(t) => t.get(index).cloned(),
        _ => None,
    }
}

/// `ChainMap.__getitem__(self, key)`: the first mapping's value for `key`
/// (`mapping[key]`, a `KeyError` passing to the next mapping), else
/// `self.__missing__(key)` — the Python method's loop, with an exact
/// dict's miss settled without raising.
fn chainmap_getitem(args: &[Object]) -> Result<Object, RuntimeError> {
    let [recv, key] = args else {
        return Err(type_error(format!(
            "__getitem__() takes exactly one argument ({} given)",
            args.len().saturating_sub(1)
        )));
    };
    let interp = crate::builtins::reentrant_interp()?;
    let maps = chainmap_maps(interp, recv)?;
    if !matches!(maps, Object::List(_) | Object::Tuple(_)) {
        // Another iterable of mappings: the generic loop.
        let globals = interp.builtins_dict();
        let it = interp.make_iter(&maps, &globals)?;
        while let Some(mapping) = interp.iter_next(&it, &globals)? {
            if let Some(v) = chainmap_probe(interp, &mapping, key)? {
                return Ok(v);
            }
        }
    } else {
        let mut i = 0;
        while let Some(mapping) = nth_map(&maps, i) {
            if let Some(v) = chainmap_probe(interp, &mapping, key)? {
                return Ok(v);
            }
            i += 1;
        }
    }
    let missing = interp.load_attr_public(recv, "__missing__")?;
    interp.call_object(missing, std::slice::from_ref(key), &[])
}

/// A ChainMap instance's own `maps` list, read without running code: the
/// name's hash computed once, and its position in a split layout
/// remembered (see [`crate::inst_dict::PosMemo`]).
fn chainmap_maps_of(inst: &crate::types::PyInstance) -> Option<Rc<RefCell<Vec<Object>>>> {
    struct MapsName {
        hash: i64,
        memo: crate::inst_dict::PosMemo,
    }
    static NAME: std::sync::OnceLock<MapsName> = std::sync::OnceLock::new();
    let n = NAME.get_or_init(|| MapsName {
        hash: crate::object::py_str_hash("maps"),
        memo: crate::inst_dict::PosMemo::new(),
    });
    let v = match inst.dict.published() {
        Some(d) => d
            .try_borrow()
            .ok()?
            .get(&crate::object::StrKeyHashed {
                s: "maps",
                hash: n.hash,
            })
            .cloned(),
        None => inst
            .dict
            .split_cell()
            .try_borrow()
            .ok()?
            .get_memo("maps", n.hash, &n.memo)
            .cloned(),
    };
    match v? {
        Object::List(l) => Some(l),
        _ => None,
    }
}

/// The native `ChainMap.__contains__` builtin's address, for
/// [`chainmap_contains_fast`]'s check.
static CHAINMAP_CONTAINS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// `key in chainmap` when the class keeps the native `__contains__`, its
/// `maps` is the instance's own list of exact dicts, and the key settles by
/// native equality (see `LeafProbe`): found in any map. `None` (nothing
/// decided) for anything else, which the full path answers.
pub(crate) fn chainmap_contains_fast(
    inst: &crate::types::PyInstance,
    key: &Object,
) -> Option<bool> {
    let want = CHAINMAP_CONTAINS.load(std::sync::atomic::Ordering::Relaxed);
    if want == 0 {
        return None;
    }
    let cls = inst.cls_raw();
    match cls.lookup("__contains__") {
        Some(Object::Builtin(b)) if Rc::as_ptr(&b) as usize == want => {}
        _ => return None,
    }
    if cls.lookup("maps").is_some() {
        return None;
    }
    let maps = chainmap_maps_of(inst)?;
    let probe = crate::object::LeafProbe::new(key)?;
    // SAFETY: views that run no code (native probes), ending with this call.
    let ms = unsafe { maps.peek() }?;
    for m in ms.iter() {
        let Object::Dict(d) = m else {
            return None;
        };
        // SAFETY: as above.
        let dd = unsafe { d.peek() }?;
        if dd.get_index_of(&probe).is_some() {
            return Some(true);
        }
        if !probe.miss_is_exact() {
            return None;
        }
    }
    Some(false)
}

/// [`chainmap_getitem`]'s leaf half (see `leaf_builtins::Fast`): a plain
/// key found by exact native equality in a list of exact dicts held in
/// the instance's own `maps` attribute. A key no map holds (the
/// `__missing__` call), or anything that could run Python, declines.
fn chainmap_getitem_leaf(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Instance(inst), key] = args else {
        return None;
    };
    // (The class's answer is cached on it under its version, and the
    // instance's slot for the name remembered; see `chainmap_maps_of`.)
    if crate::object::exotic_str_keys_possible()
        || !crate::Interpreter::class_lacks(
            inst.cls_raw(),
            crate::types::AttrKey::vm(crate::types::vm_key::CHAINMAP_MAPS),
            "maps",
        )
    {
        return None;
    }
    let maps = chainmap_maps_of(inst)?;
    let probe = crate::object::LeafProbe::new(key)?;
    // SAFETY: probes that compare natively, the value cloned out; nothing
    // runs while the views live.
    let maps = unsafe { maps.peek() }?;
    for mapping in maps.iter() {
        let Object::Dict(d) = mapping else {
            return None;
        };
        // SAFETY: as above.
        let d = unsafe { d.peek() }?;
        match d.get(&probe) {
            Some(v) => return Some(Ok(v.clone())),
            None if probe.miss_is_exact() => {}
            None => return None,
        }
    }
    None
}

/// `mapping[key]`, with a `KeyError` (or subclass) reported as `None`.
fn chainmap_probe(
    interp: &mut crate::Interpreter,
    mapping: &Object,
    key: &Object,
) -> Result<Option<Object>, RuntimeError> {
    if let Object::Dict(d) = mapping {
        crate::builtins::ensure_dict_key(key)?;
        return crate::builtins::dict_lookup(d, key);
    }
    match interp.subscr_get_public(mapping, key) {
        Ok(v) => Ok(Some(v)),
        Err(RuntimeError::PyException(e)) => {
            let key_error = Object::Type(crate::builtin_types::builtin_types().key_error.clone());
            if interp.exception_matches(&e.instance, &key_error)? {
                Ok(None)
            } else {
                Err(RuntimeError::PyException(e))
            }
        }
        Err(e) => Err(e),
    }
}

/// `ChainMap.__contains__(self, key)`: whether any mapping holds `key`.
fn chainmap_contains(args: &[Object]) -> Result<Object, RuntimeError> {
    let [recv, key] = args else {
        return Err(type_error(format!(
            "__contains__() takes exactly one argument ({} given)",
            args.len().saturating_sub(1)
        )));
    };
    let interp = crate::builtins::reentrant_interp()?;
    let maps = chainmap_maps(interp, recv)?;
    let globals = interp.builtins_dict();
    if !matches!(maps, Object::List(_) | Object::Tuple(_)) {
        let it = interp.make_iter(&maps, &globals)?;
        while let Some(mapping) = interp.iter_next(&it, &globals)? {
            if interp.contains_full(&mapping, key, &globals)? {
                return Ok(Object::Bool(true));
            }
        }
        return Ok(Object::Bool(false));
    }
    let mut i = 0;
    while let Some(mapping) = nth_map(&maps, i) {
        if interp.contains_full(&mapping, key, &globals)? {
            return Ok(Object::Bool(true));
        }
        i += 1;
    }
    Ok(Object::Bool(false))
}

// ---------------------------------------------------------------------
// `defaultdict`.

/// The `default_factory` member's docstring (CPython's `defdict_members`).
const DD_FACTORY_DOC: &str = "Factory for default value called by __missing__().";

/// `install_defaultdict(cls)`: turn the class's `default_factory` slot
/// into CPython's member descriptor: unset (never assigned, or deleted)
/// reads as `None`. The `__slots__` declaration that made the slot is an
/// implementation detail the C type doesn't have, so it leaves the class
/// dict (the layout it set up, no instance `__dict__` and no weak
/// references, stays, as in CPython).
fn install_defaultdict(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Type(cls)] = args else {
        return Err(type_error("install_defaultdict() expects a class"));
    };
    let desc = Object::SlotDescriptor(Rc::new(crate::object::SlotDescriptor {
        name: "default_factory".to_owned(),
        class_name: cls.name.clone(),
        default: Some(Object::None),
        readonly: false,
        doc: Some(DD_FACTORY_DOC),
        objclass: RefCell::new(Some(Rc::downgrade(cls))),
    }));
    {
        let mut d = cls.dict.borrow_mut();
        d.insert(DictKey(Object::from_static("default_factory")), desc);
        d.shift_remove(&DictKey(Object::from_static("__slots__")));
    }
    cls.bump_attr_version();
    // (The exact class's plain calls build in place; a subclass has its
    // own, empty, constructor hook.)
    cls.pure_new.set(Some(dd_pure_new));
    cls.pure_new_kw
        .set(Some(&crate::stdlib::functools_mod::VAR_KEYWORDS));
    Ok(Object::None)
}

/// `install_deque(deque)`: the class's plain constructions build in place
/// (see [`deque_pure_new`]).
fn install_deque(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Type(cls)] = args else {
        return Err(type_error("install_deque() expects a class"));
    };
    cls.pure_new.set(Some(deque_pure_new));
    static PARAMS: &[&str] = &["iterable", "maxlen"];
    cls.pure_new_kw.set(Some(&PARAMS));
    Ok(Object::None)
}

/// The version token of the deque class last found by [`deque_pure_new`]
/// to keep `_collections`' `__init__` and slot layout.
static PURE_NEW_VER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `deque()`, `deque(xs)`, `deque(xs, maxlen)` or `deque(maxlen=m)` of a
/// list or tuple (a range or str too, without a bound), of the exact class
/// while its `__init__` is `_collections`' own and its slots are laid out
/// as that `__init__` stores them: the instance over a copy of the items
/// (the last `maxlen` of them), as `__init__` leaves it. `None` for any
/// other call.
fn deque_pure_new(cls: &Rc<crate::types::TypeObject>, args: &[Object]) -> Option<Object> {
    const SLOTS: [&str; 4] = ["_data", "_head", "_maxlen", "_state"];
    // (A positional `maxlen`, `None` or a non-negative `int`: `d.copy()`'s
    // `type(self)(items, maxlen)`. Any other is `__init__`'s to reject.)
    let (source, maxlen) = match args {
        [] => (None, &Object::None),
        // (`deque(maxlen=m)`: no iterable.)
        [Object::Unbound, m @ Object::None] => (None, m),
        [Object::Unbound, m @ Object::Int(n)] if *n >= 0 => (None, m),
        [src] => (Some(src), &Object::None),
        [src, m @ Object::None] => (Some(src), m),
        [src, m @ Object::Int(n)] if *n >= 0 => (Some(src), m),
        _ => return None,
    };
    // The items a bound keeps: the last `maxlen` of them, as appending
    // each in turn leaves the deque.
    let kept = |xs: &[Object]| match maxlen {
        Object::Int(m) => xs[xs.len().saturating_sub(*m as usize)..].to_vec(),
        _ => xs.to_vec(),
    };
    let items: Vec<Object> = match source {
        None => Vec::new(),
        Some(Object::List(l)) => kept(&l.try_borrow().ok()?),
        Some(Object::Tuple(t)) => kept(t),
        // A deque of a range's ints or a string's characters, as
        // iterating them yields them (a range too long to hold is
        // `__init__`'s to report), the last `maxlen` under a bound
        // (`deque(range(10), maxlen=12)`).
        Some(r @ Object::Range(range)) => {
            if let Object::Int(_) = maxlen {
                // (A bounded deque never holds a long source's worth:
                // `__init__` steps that one.)
                let (a, b, by) = (range.start, range.stop, range.step);
                let short =
                    range.big.is_none() && by != 0 && a.abs_diff(b) / by.unsigned_abs() <= 4096;
                if !short {
                    return None;
                }
            }
            let mut all = crate::object::collect_small_int_range(r)?.ok()?;
            if let Object::Int(m) = maxlen {
                all.drain(..all.len().saturating_sub(*m as usize));
            }
            all
        }
        Some(Object::Str(s)) if matches!(maxlen, Object::None) => Object::str_chars(s),
        _ => return None,
    };
    let layout = cls.own_slot_layout()?;
    // (Both checks remembered for the class version last found to pass.)
    let ver = cls.attr_version.get();
    if ver == 0 || ver != PURE_NEW_VER.load(std::sync::atomic::Ordering::Relaxed) {
        match cls.lookup("__init__") {
            Some(Object::Function(f)) if f.code().qualname == "deque.__init__" => {}
            _ => return None,
        }
        if layout.len() != SLOTS.len()
            || !layout
                .iter()
                .zip(SLOTS)
                .all(|(k, n)| matches!(&k.0, Object::Str(s) if s.as_ref() == n))
        {
            return None;
        }
        PURE_NEW_VER.store(ver, std::sync::atomic::Ordering::Relaxed);
    }
    let data = Object::new_list(items);
    crate::gc_trace::track_built(&data);
    let values = [data, Object::Int(0), maxlen.clone(), Object::Int(0)];
    let inst = crate::types::PyInstance::with_slots(
        cls.clone(),
        crate::types::SlotStorage::from_layout_array(layout.clone(), values),
    );
    let obj = Object::Instance(Rc::new(inst));
    crate::gc_trace::track(&obj);
    Some(obj)
}

/// `defaultdict()`, `defaultdict(factory)` or `defaultdict(factory,
/// mapping)` of the exact class, with the factory `None`, a class, a
/// builtin or a function (callable, as `defdict_init` requires): the
/// instance over an empty dict (or a copy of the mapping's), its
/// `default_factory` set, as `__new__` and `__init__` leave it. `None`
/// for any other call.
fn dd_pure_new(cls: &Rc<crate::types::TypeObject>, args: &[Object]) -> Option<Object> {
    dd_pure_build(cls, args, &[], &[])
}

/// `defaultdict(factory, mapping, **kwds)` of the exact class (the
/// core loop's `CALL_KW` operands: `all` holds `argc` positional
/// arguments, then a value for each of `names`), as [`dd_pure_new`]
/// builds it with the keywords stored last, as `dict.__init__` stores
/// them: `defaultdict(int, a=1)`. `None` for anything else.
pub(crate) fn dd_pure_new_kw(
    cls: &Rc<crate::types::TypeObject>,
    all: &[Object],
    argc: usize,
    names: &[Object],
) -> Option<Object> {
    if argc > 2 || all.len() != argc + names.len() {
        return None;
    }
    dd_pure_build(cls, &all[..argc], names, &all[argc..])
}

/// Whether `pure` is defaultdict's constructor hook.
pub(crate) fn is_dd_pure_new(pure: crate::types::PureNew) -> bool {
    std::ptr::fn_addr_eq(pure, dd_pure_new as crate::types::PureNew)
}

fn dd_pure_build(
    cls: &Rc<crate::types::TypeObject>,
    args: &[Object],
    names: &[Object],
    values: &[Object],
) -> Option<Object> {
    let (factory, source) = match args {
        [] => (Object::None, None),
        [f @ (Object::None | Object::Type(_) | Object::Builtin(_) | Object::Function(_))] => {
            (f.clone(), None)
        }
        // `defaultdict(factory, mapping)` (`d.copy()`'s own call) of an
        // exact dict or a dict subclass's instance that reads as its
        // payload does: the table copied whole, hashes and all.
        [f @ (Object::None | Object::Type(_) | Object::Builtin(_) | Object::Function(_)), src] => {
            let d = match src {
                Object::Dict(d) => d,
                other => crate::Interpreter::plain_dict_payload(other)?,
            };
            (f.clone(), Some(d))
        }
        _ => return None,
    };
    let payload = Object::new_dict();
    if let (Some(src), Object::Dict(new)) = (source, &payload) {
        // SAFETY: a read that runs no code; the view ends with the copy.
        let table = crate::object::DictMap::clone(unsafe { src.peek() }?);
        **new.try_borrow_mut().ok()? = table;
    }
    if !names.is_empty() {
        let Object::Dict(new) = &payload else {
            return None;
        };
        let mut t = new.try_borrow_mut().ok()?;
        for (name, v) in names.iter().zip(values) {
            // (A keyword's name is an exact str: its hash and equality
            // run no code.)
            let Object::Str(_) = name else {
                return None;
            };
            t.insert(DictKey(name.clone()), v.clone());
        }
    }
    let inst = Rc::new(crate::types::PyInstance::with_native(cls.clone(), payload));
    inst.slot_set("default_factory", factory);
    let obj = Object::Instance(inst);
    crate::gc_trace::track(&obj);
    Some(obj)
}

/// `defaultdict.__init__(self, default_factory=None, /, *args, **kwds)`,
/// as CPython's `defdict_init`: the factory (callable or `None`) is set
/// first, then the rest initializes the dict.
fn dd_init(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let Some(Object::Instance(inst)) = args.first() else {
        return Err(type_error(
            "descriptor '__init__' of 'collections.defaultdict' object needs an argument",
        ));
    };
    let factory = args.get(1).cloned().unwrap_or(Object::None);
    if !matches!(factory, Object::None) && !crate::builtins::object_is_callable(&factory) {
        return Err(type_error("first argument must be callable or None"));
    }
    inst.slot_set("default_factory", factory);
    if args.len() > 2 || !kwargs.is_empty() {
        let init = crate::builtin_types::builtin_types()
            .dict_
            .dict
            .borrow()
            .get(&crate::object::StrKey("__init__"))
            .cloned()
            .ok_or_else(|| type_error("dict.__init__ is missing"))?;
        let mut rest = Vec::with_capacity(args.len() - 1);
        rest.push(args[0].clone());
        rest.extend_from_slice(&args[2..]);
        crate::builtins::reentrant_interp()?.call_object(init, &rest, kwargs)?;
    }
    Ok(Object::None)
}

/// A new value from one of the common factories, built natively: the
/// value `int()`, `list()`, `dict()`, `set()`, `float()`, `str()` or
/// `tuple()` returns.
fn builtin_factory_value(factory: &Object) -> Option<Object> {
    let Object::Type(t) = factory else {
        return None;
    };
    let bt = crate::builtin_types::builtin_types();
    Some(if Rc::ptr_eq(t, &bt.int_) {
        Object::Int(0)
    } else if Rc::ptr_eq(t, &bt.list_) {
        Object::new_list(Vec::new())
    } else if Rc::ptr_eq(t, &bt.dict_) {
        Object::new_dict()
    } else if Rc::ptr_eq(t, &bt.set_) {
        Object::new_set()
    } else if Rc::ptr_eq(t, &bt.float_) {
        Object::Float(0.0)
    } else if Rc::ptr_eq(t, &bt.str_) {
        Object::from_static("")
    } else if Rc::ptr_eq(t, &bt.tuple_) {
        Object::new_tuple(Vec::new())
    } else {
        return None;
    })
}

/// `defaultdict.__missing__(self, key)`, as CPython's `defdict_missing`:
/// `KeyError(key)` without a factory; otherwise the factory's value,
/// stored with `dict.setdefault` (the first value stored wins when the
/// factory itself fills the key — gh-91618).
fn dd_missing(args: &[Object]) -> Result<Object, RuntimeError> {
    let [recv, key] = args else {
        return Err(type_error(format!(
            "__missing__() takes exactly one argument ({} given)",
            args.len().saturating_sub(1)
        )));
    };
    let Object::Instance(inst) = recv else {
        return Err(type_error(format!(
            "descriptor '__missing__' for 'collections.defaultdict' objects doesn't apply to a '{}' object",
            crate::builtins::class_of(recv).name
        )));
    };
    let factory = dd_factory(inst).unwrap_or(Object::None);
    if matches!(factory, Object::None) {
        return Err(crate::error::key_error_object(key.clone()));
    }
    let value = match builtin_factory_value(&factory) {
        Some(v) => v,
        None => crate::builtins::reentrant_interp()?.call_object(factory, &[], &[])?,
    };
    if matches!(value, Object::List(_) | Object::Dict(_) | Object::Set(_)) {
        crate::gc_trace::track(&value);
    }
    let args = [recv.clone(), key.clone(), value];
    // (A key that hashes natively is stored by one native probe.)
    if let Some(r) = crate::builtins::dict_setdefault_leaf(&args) {
        return r;
    }
    crate::builtins::dict_setdefault(&args)
}

thread_local! {
    /// The `defaultdict`s whose factory this thread is writing the repr
    /// of (CPython's `Py_ReprEnter` in `defdict_repr`), by address.
    static DD_REPR_RUNNING: std::cell::RefCell<Vec<usize>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// `defaultdict.__repr__(self)`, as CPython's `defdict_repr`: the class's
/// name, the factory's repr (`...` when it reaches back into this
/// mapping's own repr), and `dict.__repr__(self)`.
fn dd_repr(args: &[Object]) -> Result<Object, RuntimeError> {
    let [recv @ Object::Instance(inst)] = args else {
        return Err(type_error(
            "descriptor '__repr__' of 'collections.defaultdict' object needs an argument",
        ));
    };
    let interp = crate::builtins::reentrant_interp()?;
    let key = Rc::as_ptr(inst) as usize;
    let running = DD_REPR_RUNNING.with(|r| r.borrow().contains(&key));
    let factory_repr = if running {
        "...".to_owned()
    } else {
        DD_REPR_RUNNING.with(|r| r.borrow_mut().push(key));
        let factory = dd_factory(inst).unwrap_or(Object::None);
        let r = interp.repr_object(&factory);
        DD_REPR_RUNNING.with(|r| {
            let mut r = r.borrow_mut();
            if let Some(at) = r.iter().rposition(|&k| k == key) {
                r.remove(at);
            }
        });
        r?
    };
    let dict_repr = crate::builtin_types::builtin_types()
        .dict_
        .dict
        .borrow()
        .get(&DictKey(Object::from_static("__repr__")))
        .cloned()
        .ok_or_else(|| type_error("dict has no __repr__"))?;
    let body = interp.call_object(dict_repr, std::slice::from_ref(recv), &[])?;
    let Object::Str(body) = body else {
        return Err(type_error("__repr__ returned non-string"));
    };
    let cls = inst.cls_raw();
    Ok(Object::from_str(format!(
        "{}({factory_repr}, {})",
        cls.name,
        body.as_str()
    )))
}

/// `defaultdict.copy(self)` (and `__copy__`), as CPython's `defdict_copy`:
/// `type(self)(self.default_factory, self)`, built in place for the exact
/// class.
fn dd_copy(args: &[Object]) -> Result<Object, RuntimeError> {
    let [recv @ Object::Instance(inst)] = args else {
        return Err(type_error(
            "descriptor 'copy' of 'collections.defaultdict' object needs an argument",
        ));
    };
    let factory = dd_factory(inst).unwrap_or(Object::None);
    let cls = inst.cls();
    if cls
        .pure_new
        .get()
        .is_some_and(|f| std::ptr::fn_addr_eq(f, dd_pure_new as crate::types::PureNew))
    {
        if let Some(v) = dd_pure_new(&cls, &[factory.clone(), recv.clone()]) {
            return Ok(v);
        }
    }
    crate::builtins::reentrant_interp()?.call_object(
        Object::Type(cls),
        &[factory, recv.clone()],
        &[],
    )
}

/// A `defaultdict`'s factory (its first slot, as the constructor lays it
/// out), `None` unset.
fn dd_factory(inst: &crate::types::PyInstance) -> Option<Object> {
    // SAFETY: the view ends with the clone, before anything runs.
    match unsafe { inst.slots.peek() } {
        Some(slots) => slots.get_hinted(0, "default_factory").cloned(),
        None => inst.slot_get("default_factory"),
    }
}

/// The native `defaultdict.__missing__` the module installs, by address
/// (the class's entry is it while the class keeps it).
static DD_MISSING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// `d[key]` of a `defaultdict` (`inst`, over its payload `d`) missing
/// `key`, where the class keeps the native `__missing__` and the factory
/// is one whose value builds natively (`list`, `int`, `dict`, ...): the
/// new value, stored under the key as `__missing__` stores it. `None`,
/// touching nothing, for anything else (a key only Python code compares,
/// any other factory).
pub(crate) fn dd_missing_pure(
    inst: &crate::types::PyInstance,
    d: &Rc<RefCell<DictData>>,
    key: &Object,
) -> Option<Object> {
    // (The factory first: any other one declines at once.)
    let value = {
        // SAFETY: the view ends with this block, which runs no code.
        let slots = unsafe { inst.slots.peek() }?;
        builtin_factory_value(slots.get_hinted(0, "default_factory")?)?
    };
    let ours = DD_MISSING.load(std::sync::atomic::Ordering::Relaxed);
    // (The class's `__missing__` is the native one, remembered per class
    // version.)
    let cls = inst.cls_raw();
    if ours == 0
        || !cls.memo_verdict(crate::types::Verdict::DefaultDictMissing, "", || {
            matches!(
                cls.lookup("__missing__"),
                Some(Object::Builtin(b)) if Rc::as_ptr(&b) as usize == ours
            )
        })
    {
        return None;
    }
    if crate::capi_watchers::dicts_active() {
        return None;
    }
    let probe = crate::object::LeafProbe::new(key)?;
    {
        let mut m = d.try_borrow_mut().ok()?;
        match m.probe_entry(&probe) {
            crate::dictmap::ProbeEntry::Vacant(e) if probe.miss_is_exact() => {
                e.insert(DictKey(key.clone()), value.clone());
            }
            _ => return None,
        }
    }
    if matches!(value, Object::List(_) | Object::Dict(_) | Object::Set(_)) {
        crate::gc_trace::track(&value);
    }
    crate::object::dict_watch_bump(d);
    crate::object::dict_mutation_event(d);
    Some(value)
}

/// `d[key]` of a `defaultdict` whose class keeps the native `__getitem__`
/// and `__missing__` and whose factory builds its value natively: the item,
/// or the new one stored as [`dd_missing_pure`] stores it, in one probe.
/// `None`, touching nothing, for anything else.
pub(crate) fn dd_native_item(inst: &crate::types::PyInstance, key: &Object) -> Option<Object> {
    let Some(Object::Dict(d)) = inst.native.get() else {
        return None;
    };
    // SAFETY: a view that ends with this test, which runs no code.
    let native = matches!(
        unsafe { inst.slots.peek() }?.get_hinted(0, "default_factory")?,
        Object::Type(t) if t.flags.is_builtin
    );
    if !native
        || !inst
            .class_dunder(crate::types::Dunder::GetItem)
            .dict_owner()
    {
        return None;
    }
    {
        let probe = crate::object::LeafProbe::new(key)?;
        // SAFETY: a read that runs no code, ending with this block.
        if let Some(v) = unsafe { d.peek() }?.get_hot(&probe) {
            return Some(crate::clone_hot(v));
        }
    }
    dd_missing_pure(inst, d, key)
}

/// The native `__missing__` that `d[key]` of the `defaultdict` `inst`
/// ends up calling: it has a factory, its payload misses `key` (one that
/// hashes natively,
/// so the miss ran no code and is exact), and its class keeps `dict`'s
/// `__getitem__` and the native `__missing__`. For a caller that runs the
/// method where the read stands (the factory may be any callable); the
/// method is the class's own, alive while the class's version stands.
/// `None` for anything else, nothing touched.
pub(crate) fn dd_missing_callable(
    inst: &crate::types::PyInstance,
    key: &Object,
) -> Option<*const crate::object::BuiltinFn> {
    {
        // SAFETY: the view ends with this block, which runs no code.
        let slots = unsafe { inst.slots.peek() }?;
        if matches!(slots.get_hinted(0, "default_factory")?, Object::None) {
            return None;
        }
    }
    let Some(Object::Dict(d)) = inst.native.get() else {
        return None;
    };
    let probe = crate::object::LeafProbe::new(key)?;
    // SAFETY: a read that runs no code, ending before anything does.
    let m = unsafe { d.peek() }?;
    if m.get_hot(&probe).is_some() || !probe.miss_is_exact() {
        return None;
    }
    let ours = DD_MISSING.load(std::sync::atomic::Ordering::Relaxed);
    let cls = inst.cls_raw();
    if ours == 0
        || !cls.memo_verdict(crate::types::Verdict::DefaultDictMissing, "", || {
            matches!(
                cls.lookup("__missing__"),
                Some(Object::Builtin(b)) if Rc::as_ptr(&b) as usize == ours
            )
        })
        || !inst
            .class_dunder(crate::types::Dunder::GetItem)
            .dict_owner()
    {
        return None;
    }
    Some(ours as *const crate::object::BuiltinFn)
}

// ---------------------------------------------------------------------
// `_count_elements`.

/// The dict a `Counter`-style tally may update directly: an exact dict,
/// or a dict subclass whose class keeps `dict.get` and `dict.__setitem__`
/// (CPython's `_count_elements` fast-path test).
fn tally_dict(mapping: &Object) -> Option<Rc<RefCell<DictData>>> {
    match mapping {
        Object::Dict(d) => Some(d.clone()),
        Object::Instance(inst) => {
            let Some(Object::Dict(d)) = inst.native.get() else {
                return None;
            };
            let cls = inst.cls_raw();
            let bt = crate::builtin_types::builtin_types();
            let same = |name: &str| {
                let base = bt
                    .dict_
                    .dict
                    .borrow()
                    .get(&crate::object::StrKey(name))
                    .cloned();
                match (cls.lookup(name), base) {
                    (Some(Object::Builtin(a)), Some(Object::Builtin(b))) => Rc::ptr_eq(&a, &b),
                    _ => false,
                }
            };
            (same("get") && same("__setitem__")).then(|| d.clone())
        }
        _ => None,
    }
}

/// Count the leading run of `items` whose keys probe natively and whose
/// counts are machine ints into `d`, under one view of it (nothing runs
/// code, so one change notice covers the run): how many were counted.
/// The first item it can't take, and the rest, are the caller's.
fn tally_run(d: &Rc<RefCell<DictData>>, items: &[Object]) -> usize {
    if crate::capi_watchers::dicts_active() {
        return 0;
    }
    // SAFETY: native probes and int counts run no code; the view ends
    // before the notices below.
    let Some(m) = (unsafe { d.peek_mut() }) else {
        return 0;
    };
    let (mut done, mut added) = (0, false);
    for key in items {
        let Some(probe) = crate::object::LeafProbe::new(key) else {
            break;
        };
        match m.probe_entry(&probe) {
            crate::dictmap::ProbeEntry::Occupied(e) => match e.into_mut() {
                Object::Int(n) if *n < i64::MAX => *n += 1,
                _ => break,
            },
            crate::dictmap::ProbeEntry::Vacant(e) if probe.miss_is_exact() => {
                e.insert(DictKey(key.clone()), Object::Int(1));
                added = true;
            }
            crate::dictmap::ProbeEntry::Vacant(_) => break,
        }
        done += 1;
    }
    if done > 0 {
        if added {
            crate::object::dict_watch_bump(d);
        }
        crate::object::dict_mutation_event(d);
    }
    done
}

/// Count one element into `d` (`d[key] = d.get(key, 0) + 1`).
fn tally_one(
    interp: &mut crate::Interpreter,
    d: &Rc<RefCell<DictData>>,
    key: &Object,
) -> Result<(), RuntimeError> {
    // A plain key and an `int` count: in place.
    if let Some(probe) = crate::object::LeafProbe::new(key) {
        if !crate::capi_watchers::dicts_active() {
            if let Ok(mut m) = d.try_borrow_mut() {
                match m.probe_entry(&probe) {
                    crate::dictmap::ProbeEntry::Occupied(e) => {
                        if let Object::Int(n) = e.into_mut() {
                            if *n < i64::MAX {
                                *n += 1;
                                drop(m);
                                crate::object::dict_mutation_event(d);
                                return Ok(());
                            }
                        }
                    }
                    crate::dictmap::ProbeEntry::Vacant(e) if probe.miss_is_exact() => {
                        e.insert(DictKey(key.clone()), Object::Int(1));
                        drop(m);
                        crate::object::dict_watch_bump(d);
                        crate::object::dict_mutation_event(d);
                        return Ok(());
                    }
                    crate::dictmap::ProbeEntry::Vacant(_) => {}
                }
            }
        }
    }
    crate::builtins::ensure_hashable(key)?;
    // An instance key (a class with a Python `__hash__`): one probe for
    // the read and the store.
    if matches!(key, Object::Instance(_)) && !crate::capi_watchers::dicts_active() {
        return crate::object::dict_reentrant_tally(d, key, &mut |old| {
            interp.binary_op_public(old, &Object::Int(1), weavepy_compiler::BinOpKind::Add)
        });
    }
    let new = match crate::builtins::dict_lookup(d, key)? {
        None => Object::Int(1),
        Some(old) => {
            interp.binary_op_public(&old, &Object::Int(1), weavepy_compiler::BinOpKind::Add)?
        }
    };
    crate::builtins::dict_insert(d, key.clone(), new)?;
    Ok(())
}

/// `count_elements(mapping, iterable)`: the tally `_count_elements` runs
/// when `mapping` is a dict it may update directly (see [`tally_dict`]):
/// `True` when done, `False` (nothing consumed) for the Python loop over
/// `mapping.get` and `mapping[key] = …`.
fn count_elements(args: &[Object]) -> Result<Object, RuntimeError> {
    let [mapping, iterable] = args else {
        return Err(type_error(
            "count_elements() expects a mapping and an iterable",
        ));
    };
    let Some(d) = tally_dict(mapping) else {
        return Ok(Object::Bool(false));
    };
    let interp = crate::builtins::reentrant_interp()?;
    match iterable {
        Object::Str(s) => {
            for c in s.chars() {
                tally_one(interp, &d, &Object::from_char(c))?;
            }
        }
        Object::List(items) => {
            // (The leading plain keys under one view: see `tally_run`.)
            // SAFETY: a view that runs no code, ending with the statement.
            let mut i = unsafe { items.peek() }.map_or(0, |xs| tally_run(&d, xs));
            // Snapshot-free: the list may change under a key's `__eq__`.
            loop {
                let item = items.borrow().get(i).cloned();
                let Some(item) = item else { break };
                tally_one(interp, &d, &item)?;
                i += 1;
            }
        }
        Object::Tuple(items) => {
            let done = tally_run(&d, items);
            for item in items.iter().skip(done) {
                tally_one(interp, &d, item)?;
            }
        }
        _ => {
            let globals = interp.builtins_dict();
            let it = interp.make_iter(iterable, &globals)?;
            // (An adapter's calls in a row, while what they give are plain
            // keys.)
            while let Some(item) = interp.iter_next_into(&it, &globals, &mut |x| {
                let plain = matches!(x, Object::Int(_) | Object::Str(_))
                    && tally_run(&d, std::slice::from_ref(&x)) == 1;
                (!plain).then_some(x)
            })? {
                tally_one(interp, &d, &item)?;
            }
        }
    }
    Ok(Object::Bool(true))
}

/// `_asdict_plain(obj, field_marker)`: `dataclasses.asdict(obj)` with the
/// default `dict` factory, for a tree of plain dataclass instances, exact
/// lists, tuples and dicts, and `None`, bools, numbers, strings and bytes:
/// the copy `_asdict_inner` makes, read with no code run. `field_marker`
/// is `dataclasses._FIELD` (the kind of field `fields()` keeps). `None`
/// for anything else (another value, a field read through a descriptor,
/// a tree too deep), which the Python path copies, or while a trace or
/// profile hook watches.
fn asdict_plain(args: &[Object]) -> Result<Object, RuntimeError> {
    let [obj @ Object::Instance(_), Object::Instance(marker)] = args else {
        return Ok(Object::None);
    };
    if crate::trace::any_watchers_active() || crate::object::exotic_str_keys_possible() {
        return Ok(Object::None);
    }
    Ok(asdict_value(obj, marker, 0, false).unwrap_or(Object::None))
}

/// `_static_attr(obj, name, missing, unknown)`: what
/// `inspect.getattr_static(obj, name)` finds, `missing` where it raises
/// `AttributeError`, and `unknown` for its Python body to answer: an
/// object of another kind, a class or metaclass with a `__dict__` of its
/// own making, a value on both the instance and its class that may be a
/// data descriptor, or while a trace or profile hook watches.
fn static_attr(args: &[Object]) -> Result<Object, RuntimeError> {
    let [obj, Object::Str(name), missing, unknown] = args else {
        return Ok(args.last().cloned().unwrap_or(Object::None));
    };
    if crate::trace::any_watchers_active() || crate::object::exotic_str_keys_possible() {
        return Ok(unknown.clone());
    }
    Ok(match static_attr_find(obj, name) {
        Some(Some(v)) => v,
        Some(None) => missing.clone(),
        None => unknown.clone(),
    })
}

/// [`static_attr`]'s answer: `None` when it has none.
fn static_attr_find(obj: &Object, name: &crate::shared_value::SharedStr) -> Option<Option<Object>> {
    let cls = match obj {
        Object::Instance(inst) => {
            let cls = inst.cls_raw();
            if inst.native.get().is_some()
                || cls.native_kind.get() != 0
                || cls.c_ext_ptr.get() != 0
                || !matches!(
                    cls.lookup("__dict__"),
                    None | Some(Object::SlotDescriptor(_))
                )
            {
                return None;
            }
            // SAFETY: a read that runs no code, its value cloned before
            // anything else does.
            let own = unsafe {
                match inst.dict.published() {
                    Some(d) => d.peek()?.get(&crate::object::StrKey(name)).cloned(),
                    None => inst.dict.split_peek()?.get(name).cloned(),
                }
            };
            let shared = class_static_attr(cls, name)?;
            return match (own, shared) {
                (Some(v), None) => Some(Some(v)),
                // (A function and a plain value are no data descriptors.)
                (
                    Some(v),
                    Some(
                        Object::Function(_)
                        | Object::None
                        | Object::Bool(_)
                        | Object::Int(_)
                        | Object::Float(_)
                        | Object::Str(_)
                        | Object::Tuple(_)
                        | Object::List(_)
                        | Object::Dict(_),
                    ),
                ) => Some(Some(v)),
                (Some(_), Some(_)) => None,
                (None, shared) => Some(shared),
            };
        }
        Object::Type(t) => {
            if t.c_ext_ptr.get() != 0 {
                return None;
            }
            let found = class_static_attr(t, name)?;
            return if found.is_some() {
                Some(found)
            } else {
                class_static_attr(&t.metaclass_or_type(), name)
            };
        }
        Object::None
        | Object::Bool(_)
        | Object::Int(_)
        | Object::Long(_)
        | Object::Float(_)
        | Object::Str(_)
        | Object::Bytes(_)
        | Object::Tuple(_)
        | Object::List(_)
        | Object::Dict(_)
        | Object::Set(_)
        | Object::FrozenSet(_) => crate::builtins::class_of(obj),
        _ => return None,
    };
    class_static_attr(&cls, name)
}

/// `inspect`'s `_check_class(cls, name)`: the first entry `name` in the
/// dictionaries along `cls`'s MRO; `None` when a metaclass on the way
/// hides its classes' `__dict__`.
fn class_static_attr(
    cls: &crate::types::TypeObject,
    name: &crate::shared_value::SharedStr,
) -> Option<Option<Object>> {
    let type_ = &crate::builtin_types::builtin_types().type_;
    let mro = cls.mro.try_borrow().ok()?;
    let mut plain = Rc::as_ptr(type_);
    for entry in mro.iter() {
        {
            let meta = entry.metaclass.try_borrow().ok()?;
            if let Some(meta) = meta.as_ref() {
                if Rc::as_ptr(meta) != plain {
                    let takes = meta.memo_verdict(crate::types::Verdict::TypeDictPlain, "", || {
                        meta.c_ext_ptr.get() == 0
                            && meta
                                .lookup_with_owner("__dict__")
                                .is_some_and(|(_, owner)| Rc::ptr_eq(&owner, type_))
                    });
                    if !takes {
                        return None;
                    }
                    plain = Rc::as_ptr(meta);
                }
            }
        }
        let d = entry.dict.try_borrow().ok()?;
        if let Some(v) = d.get(&crate::object::StrKey(name)) {
            return Some(Some(v.clone()));
        }
    }
    Some(None)
}

/// `_astuple_plain(obj, field_marker)`: `dataclasses.astuple(obj)` with
/// the default `tuple` factory, as [`asdict_plain`] copies a tree for
/// `asdict` (the same values and containers, each dataclass instance a
/// tuple of its fields' copies, as `_astuple_inner` makes it). `None` for
/// anything else, which the Python path copies.
fn astuple_plain(args: &[Object]) -> Result<Object, RuntimeError> {
    let [obj @ Object::Instance(_), Object::Instance(marker)] = args else {
        return Ok(Object::None);
    };
    if crate::trace::any_watchers_active() || crate::object::exotic_str_keys_possible() {
        return Ok(Object::None);
    }
    Ok(asdict_value(obj, marker, 0, true).unwrap_or(Object::None))
}

/// [`asdict_plain`]'s copy of `x`, `depth` levels down (each dataclass
/// instance a tuple of its fields' values when `as_tuple`, for
/// [`astuple_plain`]).
fn asdict_value(
    x: &Object,
    marker: &Rc<crate::types::PyInstance>,
    depth: u32,
    as_tuple: bool,
) -> Option<Object> {
    if depth >= COPY_DEPTH {
        return None;
    }
    match x {
        Object::None
        | Object::Bool(_)
        | Object::Int(_)
        | Object::Long(_)
        | Object::Float(_)
        | Object::Complex(_)
        | Object::Str(_)
        | Object::Bytes(_) => Some(x.clone()),
        Object::List(l) => {
            let items = l.try_borrow().ok()?.clone();
            let out = items
                .iter()
                .map(|v| asdict_value(v, marker, depth + 1, as_tuple))
                .collect::<Option<Vec<_>>>()?;
            let y = Object::new_list(out);
            crate::gc_trace::track(&y);
            Some(y)
        }
        Object::Tuple(t) => {
            let out = t
                .iter()
                .map(|v| asdict_value(v, marker, depth + 1, as_tuple))
                .collect::<Option<Vec<_>>>()?;
            Some(Object::new_tuple(out))
        }
        Object::Dict(d) => {
            let entries: Vec<(Object, Object)> = d
                .try_borrow()
                .ok()?
                .iter()
                .map(|(k, v)| (k.0.clone(), v.clone()))
                .collect();
            let mut out =
                DictData::with_capacity_and_hasher(entries.len(), crate::fasthash::FxBuildHasher);
            for (k, v) in &entries {
                let (k, v) = (
                    asdict_value(k, marker, depth + 1, as_tuple)?,
                    asdict_value(v, marker, depth + 1, as_tuple)?,
                );
                // (Keys of these kinds hash natively.)
                out.insert(DictKey(k), v);
            }
            let y = Object::Dict(Rc::new(RefCell::new(out)));
            crate::gc_trace::track(&y);
            Some(y)
        }
        Object::Instance(inst) => asdict_instance(inst, marker, depth, as_tuple),
        _ => None,
    }
}

/// [`asdict_value`] of a plain dataclass instance: its fields (the
/// `__dataclass_fields__` entries whose `_field_type` is `marker`), in
/// order, each read from its dict under the default attribute access with
/// no descriptor of the name on the class.
fn asdict_instance(
    inst: &Rc<crate::types::PyInstance>,
    marker: &Rc<crate::types::PyInstance>,
    depth: u32,
    as_tuple: bool,
) -> Option<Object> {
    let cls = inst.cls_raw();
    if inst.native.get().is_some()
        || cls.native_kind.get() != 0
        || cls.c_ext_ptr.get() != 0
        || !cls
            .dunder(crate::types::Dunder::GetAttribute)
            .object_owner()
    {
        return None;
    }
    let Some(Object::Dict(fields)) = cls.lookup("__dataclass_fields__") else {
        return None;
    };
    let fields: Vec<Object> = fields.try_borrow().ok()?.values().cloned().collect();
    let mut out = DictData::with_capacity_and_hasher(
        if as_tuple { 0 } else { fields.len() },
        crate::fasthash::FxBuildHasher,
    );
    let mut row = Vec::new();
    for f in &fields {
        let Object::Instance(fi) = f else {
            return None;
        };
        let (name, kind) = {
            let slots = fi.slots.try_borrow().ok()?;
            (
                slots.get("name")?.clone(),
                slots.get("_field_type")?.clone(),
            )
        };
        // (A class variable or init-only pseudo-field: not a field.)
        match &kind {
            Object::Instance(k) if Rc::ptr_eq(k, marker) => {}
            Object::Instance(_) => continue,
            _ => return None,
        }
        let Object::Str(name) = name else {
            return None;
        };
        // (A class attribute of the name may only be a plain default.)
        match cls.lookup(&name) {
            None
            | Some(
                Object::None
                | Object::Bool(_)
                | Object::Int(_)
                | Object::Float(_)
                | Object::Str(_)
                | Object::Bytes(_),
            ) => {}
            Some(_) => return None,
        }
        let v = match inst.dict.published() {
            Some(d) => d
                .try_borrow()
                .ok()?
                .get(&crate::object::StrKey(&name))
                .cloned(),
            None => inst
                .dict
                .split_cell()
                .try_borrow()
                .ok()?
                .get_str(&name)
                .cloned(),
        }?;
        let v = asdict_value(&v, marker, depth + 1, as_tuple)?;
        if as_tuple {
            row.push(v);
        } else {
            out.insert(DictKey(Object::Str(name)), v);
        }
    }
    if as_tuple {
        return Some(Object::new_tuple(row));
    }
    let y = Object::Dict(Rc::new(RefCell::new(out)));
    crate::gc_trace::track(&y);
    Some(y)
}

/// `_most_common_plain(counter, n)`: `Counter.most_common(n)` of an exact
/// `Counter` (the caller checks) whose counts are all plain ints: the `n`
/// largest `(key, count)` pairs, ties in insertion order, as
/// `heapq.nlargest(n, self.items(), key=itemgetter(1))` gives them. `None`
/// for anything else, or while a trace or profile hook watches.
fn most_common_plain(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Instance(inst), Object::Int(n)] = args else {
        return Ok(Object::None);
    };
    if crate::trace::any_watchers_active() {
        return Ok(Object::None);
    }
    let Some(Object::Dict(d)) = inst.native.get() else {
        return Ok(Object::None);
    };
    let Ok(d) = d.try_borrow() else {
        return Ok(Object::None);
    };
    let mut items = Vec::with_capacity(d.len());
    for (k, v) in d.iter() {
        let count = match *v {
            Object::Int(i) => i,
            Object::Bool(b) => i64::from(b),
            _ => return Ok(Object::None),
        };
        items.push((count, k, v));
    }
    // (A stable sort: equal counts keep insertion order, as `nlargest`'s
    // decreasing tie-break index keeps it.)
    items.sort_by_key(|item| std::cmp::Reverse(item.0));
    let take = usize::try_from(*n).unwrap_or(0).min(items.len());
    let out: Vec<Object> = items[..take]
        .iter()
        .map(|(_, k, v)| Object::new_tuple_array([k.0.clone(), (*v).clone()]))
        .collect();
    drop(d);
    let list = Object::new_list(out);
    crate::gc_trace::track(&list);
    Ok(list)
}

/// `_find_caller(stacklevel, srcfile)`: `Logger.findCaller`'s walk for a
/// call with no stack text wanted, as `(co_filename, f_lineno, co_name,
/// None)` read off the running stack with no frame object made (the
/// Python walk's `sys._getframe` registers every activation up the chain,
/// which then leave the slow way). Called by `findCaller` itself, whose
/// activation is the walk's start: each step back that isn't a frame of
/// the logging module (`srcfile`) or of the import machinery counts one
/// level down, and the walk stops early at the outermost frame, as the
/// Python loop does. `None`, the walk left to the Python loop, for a level
/// below one (the answer is `findCaller`'s own line), another thread's or
/// a finalizer's stack, and where `os.path.normcase` isn't the identity.
fn find_caller(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Int(level), Object::Str(src)] = args else {
        return Ok(Object::None);
    };
    if *level < 1 || cfg!(not(unix)) {
        return Ok(Object::None);
    }
    let Ok(ip) = crate::builtins::reentrant_interp() else {
        return Ok(Object::None);
    };
    match crate::vm_singletons::current_frame_stack() {
        Some(fs) if Rc::ptr_eq(&ip.frame_stack, &fs) => {}
        _ => return Ok(Object::None),
    }
    let total = ip.stack_depth();
    let mut level = *level;
    let mut d = 0usize;
    let mut at = None;
    while level > 0 && d + 1 < total {
        d += 1;
        let Some((code, line, _)) = ip.frame_context_at(d) else {
            return Ok(Object::None);
        };
        let name: &str = &code.filename;
        let internal =
            name == src.as_ref() || (name.contains("importlib") && name.contains("_bootstrap"));
        if !internal {
            level -= 1;
        }
        at = Some((code, line));
    }
    let Some((code, line)) = at else {
        return Ok(Object::None);
    };
    let ident = |name: &str, plain: &str| {
        crate::builtins::code_synthetic_attr(&code, name).unwrap_or_else(|| Object::from_str(plain))
    };
    Ok(Object::new_tuple(vec![
        ident("co_filename", &code.filename),
        Object::Int(i64::from(line)),
        ident("co_name", &code.name),
        Object::None,
    ]))
}

/// The original `Logger.isEnabledFor` the native log methods require of a
/// logger's class (see [`log_methods`]).
static LOG_IS_ENABLED_FOR: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// `_log_methods(Logger)`: native `debug`, `info`, `warning`, `error` and
/// `critical` for `logging.Logger`, as `(name, method)` pairs for the
/// module to assign. A call on a logger that is disabled for the level, as
/// its class's own `isEnabledFor` would find it (`disabled`, or `False`
/// cached for the level), with no keywords and no trace or profile hook
/// set, returns `None` at once; anything else calls the Python method.
fn log_methods(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Type(cls)] = args else {
        return Err(type_error("_log_methods() expects the Logger class"));
    };
    let dict = cls.dict.borrow();
    let Some(Object::Function(enabled)) = dict.get(&crate::object::StrKey("isEnabledFor")) else {
        return Err(type_error("_log_methods(): no isEnabledFor"));
    };
    LOG_IS_ENABLED_FOR.store(
        Rc::as_ptr(enabled) as usize,
        std::sync::atomic::Ordering::Relaxed,
    );
    let table: [(&'static str, crate::stdlib::struct_mod::Fast); 5] = [
        ("debug", |a| log_disabled(a, 10)),
        ("info", |a| log_disabled(a, 20)),
        ("warning", |a| log_disabled(a, 30)),
        ("error", |a| log_disabled(a, 40)),
        ("critical", |a| log_disabled(a, 50)),
    ];
    let mut out = Vec::with_capacity(table.len());
    for (name, fast) in table {
        let orig = dict
            .get(&crate::object::StrKey(name))
            .cloned()
            .ok_or_else(|| type_error(format!("_log_methods(): no {name} to replace")))?;
        out.push(Object::new_tuple(vec![
            Object::from_static(name),
            crate::stdlib::struct_mod::fast_method(cls, name, fast, orig, true),
        ]));
    }
    Ok(Object::new_list(out))
}

/// A log method's leaf half: `None` for a call at `level` on a logger the
/// level is disabled for (see [`log_methods`]); `None`, the call left to
/// the Python method, for anything else.
fn log_disabled(args: &[Object], level: i64) -> Option<Result<Object, RuntimeError>> {
    let [Object::Instance(inst), _msg, ..] = args else {
        return None;
    };
    if crate::trace::any_watchers_active() {
        return None;
    }
    let enabled = crate::Interpreter::instance_dunder_function(
        inst,
        crate::types::AttrKey::vm(crate::types::vm_key::LOG_ENABLED_FOR),
        "isEnabledFor",
    )?;
    if Rc::as_ptr(&enabled) as usize
        != LOG_IS_ENABLED_FOR.load(std::sync::atomic::Ordering::Relaxed)
    {
        return None;
    }
    // (The two names' hashes, once per process.)
    static HASHES: std::sync::OnceLock<(i64, i64)> = std::sync::OnceLock::new();
    let &(disabled, cache) = HASHES.get_or_init(|| {
        (
            crate::object::py_str_hash("disabled"),
            crate::object::py_str_hash("_cache"),
        )
    });
    static DISABLED: crate::inst_dict::PosMemo = crate::inst_dict::PosMemo::new();
    static CACHE: crate::inst_dict::PosMemo = crate::inst_dict::PosMemo::new();
    match inst.attr_get_memo("disabled", disabled, &DISABLED)? {
        Object::Bool(true) => return Some(Ok(Object::None)),
        Object::Bool(false) => {}
        _ => return None,
    }
    let Object::Dict(cache) = inst.attr_get_memo("_cache", cache, &CACHE)? else {
        return None;
    };
    let cached = cache
        .try_borrow()
        .ok()?
        .get(&crate::object::LeafProbe::new(&Object::Int(level))?)
        .cloned();
    matches!(cached, Some(Object::Bool(false))).then_some(Ok(Object::None))
}

/// How deep [`asdict_value`] nests before leaving the copy to Python.
const COPY_DEPTH: u32 = 200;

pub fn build(_cache: &ModuleCache) -> Rc<PyModule> {
    let dict = Rc::new(RefCell::new(DictData::default()));
    {
        let mut d = dict.borrow_mut();
        d.insert(
            DictKey(Object::from_static("__name__")),
            Object::from_static("_weave_collections"),
        );
        for (name, f) in [
            (
                "_deepcopy_plain",
                crate::stdlib::copy_native::deepcopy_plain
                    as fn(&[Object]) -> Result<Object, RuntimeError>,
            ),
            ("_copy_plain", crate::stdlib::copy_native::copy_plain),
            ("_most_common_plain", most_common_plain),
            ("_asdict_plain", asdict_plain),
            ("_astuple_plain", astuple_plain),
            ("_static_attr", static_attr),
            ("_log_methods", log_methods),
            ("_find_caller", find_caller),
            ("_log_natives", crate::stdlib::logging_native::log_natives),
            ("_toml_loads", crate::stdlib::toml_native::toml_loads),
            (
                "_pformat_plain",
                crate::stdlib::pprint_native::pformat_plain,
            ),
        ] {
            let b = Rc::new(BuiltinFn {
                name,
                binds_instance: false,
                call: Box::new(f),
                call_kw: None,
            });
            // The copy and the count ranking read plain values and decline
            // anything else: their bodies run no code, so compiled callers
            // call them in place (`copy.deepcopy`, `most_common(n)`).
            if !matches!(
                name,
                "_log_methods" | "_find_caller" | "_log_natives" | "_toml_loads"
            ) {
                crate::leaf_builtins::register(&b);
            }
            d.insert(DictKey(Object::from_static(name)), Object::Builtin(b));
        }
        let mut reg = |export: &'static str,
                       name: &'static str,
                       f: fn(&[Object]) -> Result<Object, RuntimeError>| {
            d.insert(
                DictKey(Object::from_static(export)),
                Object::Builtin(Rc::new(BuiltinFn {
                    name,
                    binds_instance: true,
                    call: Box::new(f),
                    call_kw: None,
                })),
            );
        };
        reg("append", "append", deque_append);
        reg("appendleft", "appendleft", deque_appendleft);
        reg("pop", "pop", deque_pop);
        reg("popleft", "popleft", deque_popleft);
        reg("__len__", "__len__", deque_len);
        reg("__bool__", "__bool__", deque_bool);
        reg("__getitem__", "__getitem__", deque_getitem);
        reg("rotate", "rotate", deque_rotate);
        reg("_extend_items", "_extend_items", deque_extend_items);
        reg("_extend_method", "_extend_method", deque_extend_method);
        reg(
            "_contains_method",
            "_contains_method",
            deque_contains_method,
        );
        reg("_eq_method", "_eq_method", deque_eq_method);
        reg("_plain_find", "_plain_find", deque_plain_find);
        reg("_plain_method", "_plain_method", deque_plain_method);
        reg("_plain_count", "_plain_count", deque_plain_count);
        reg("__iter__", "__iter__", deque_iter);
        reg("__reversed__", "__reversed__", deque_reversed);
        reg("iterator_index", "iterator_index", deque_iterator_index);
        reg(
            "install_tuplegetter",
            "install_tuplegetter",
            install_tuplegetter,
        );
        reg("tuplegetter_init", "tuplegetter_init", tuplegetter_init);
        reg(
            "tuplegetter_index",
            "tuplegetter_index",
            tuplegetter_index_builtin,
        );
        reg("tuplegetter_get", "__get__", tuplegetter_get);
        reg(
            "install_defaultdict",
            "install_defaultdict",
            install_defaultdict,
        );
        reg("dd_missing", "__missing__", dd_missing);
        reg("dd_repr", "__repr__", dd_repr);
        reg("dd_copy", "copy", dd_copy);
        reg("install_deque", "install_deque", install_deque);
        reg("count_elements", "count_elements", count_elements);
        reg(
            "namedtuple_register",
            "namedtuple_register",
            namedtuple_register,
        );
        reg(
            "namedtuple_register_make",
            "namedtuple_register_make",
            namedtuple_register_make,
        );
        reg("namedtuple_make", "namedtuple_make", namedtuple_make);
        reg("chainmap_getitem", "__getitem__", chainmap_getitem);
        reg("chainmap_contains", "__contains__", chainmap_contains);
        reg(
            "namedtuple_replace",
            "namedtuple_replace",
            namedtuple_replace,
        );
        reg("iterator_next", "__next__", deque_iterator_next);
        reg(
            "reverse_iterator_next",
            "__next__",
            deque_reverse_iterator_next,
        );
        d.insert(
            DictKey(Object::from_static("dd_init")),
            Object::Builtin(Rc::new(BuiltinFn {
                name: "__init__",
                binds_instance: true,
                call: Box::new(|a: &[Object]| dd_init(a, &[])),
                call_kw: Some(Box::new(dd_init)),
            })),
        );
        if let Some(Object::Builtin(b)) = d.get(&DictKey(Object::from_static("dd_missing"))) {
            DD_MISSING.store(Rc::as_ptr(b) as usize, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(Object::Builtin(b)) = d.get(&DictKey(Object::from_static("chainmap_contains")))
        {
            CHAINMAP_CONTAINS.store(Rc::as_ptr(b) as usize, std::sync::atomic::Ordering::Relaxed);
        }
        // The deque iterators' steps, as leaves (`list(dq)`, `for x in dq`).
        for (key, fast) in [
            (
                "iterator_next",
                deque_iterator_next_leaf as crate::leaf_builtins::Fast,
            ),
            ("reverse_iterator_next", deque_reverse_iterator_next_leaf),
        ] {
            if let Some(Object::Builtin(b)) = d.get(&DictKey(Object::from_static(key))) {
                crate::leaf_builtins::register_fast(b, fast);
                let slot = if key == "iterator_next" {
                    &ITER_NEXT
                } else {
                    &RITER_NEXT
                };
                slot.store(Rc::as_ptr(b) as usize, std::sync::atomic::Ordering::Relaxed);
            }
        }
        // The `OrderedDict` methods (see `collections_odict`).
        for (export, name, body, kw) in super::collections_odict::exports() {
            d.insert(
                DictKey(Object::from_static(export)),
                Object::Builtin(Rc::new(BuiltinFn {
                    name,
                    binds_instance: true,
                    call: Box::new(body),
                    call_kw: kw.map(|kw| {
                        Box::new(kw)
                            as Box<
                                dyn Fn(
                                        &[Object],
                                        &[(String, Object)],
                                    )
                                        -> Result<Object, RuntimeError>
                                    + Send
                                    + Sync,
                            >
                    }),
                })),
            );
        }
        for (i, name) in [
            "od_iter",
            "odv_keys_iter",
            "odv_values_iter",
            "odv_items_iter",
        ]
        .into_iter()
        .enumerate()
        {
            if let Some(Object::Builtin(b)) = d.get(&DictKey(Object::from_static(name))) {
                super::collections_odict::note_iter_builtin(i, b);
            }
        }
        for name in super::collections_odict::LEAVES {
            if let Some(Object::Builtin(b)) = d.get(&DictKey(Object::from_static(name))) {
                crate::leaf_builtins::register(b);
            }
        }
        for (name, fast) in super::collections_odict::leaf_halves() {
            if let Some(Object::Builtin(b)) = d.get(&DictKey(Object::from_static(name))) {
                crate::leaf_builtins::register_fast(b, fast);
                if let Some((_, names)) = super::collections_odict::leaf_kw_names()
                    .into_iter()
                    .find(|(n, _)| *n == name)
                {
                    crate::leaf_builtins::register_fast_kw(b, names, fast);
                }
            }
        }
        // The end operations, length, truth and iterator construction run
        // no Python code (the iterator steps have leaf halves, above). Indexing and rotation require
        // an argument guard because index coercion can invoke Python's
        // __index__ protocol.
        for name in [
            "append",
            "appendleft",
            "pop",
            "popleft",
            "__len__",
            "__bool__",
            "__iter__",
            "__reversed__",
            "tuplegetter_get",
        ] {
            if let Some(Object::Builtin(b)) = d.get(&DictKey(Object::from_static(name))) {
                crate::leaf_builtins::register(b);
            }
        }
        for (name, fast) in [
            (
                "__getitem__",
                deque_getitem_leaf as crate::leaf_builtins::Fast,
            ),
            ("rotate", deque_rotate_leaf as crate::leaf_builtins::Fast),
            ("chainmap_getitem", chainmap_getitem_leaf),
            ("namedtuple_replace", namedtuple_replace_leaf),
        ] {
            if let Some(Object::Builtin(b)) = d.get(&DictKey(Object::from_static(name))) {
                crate::leaf_builtins::register_fast(b, fast);
            }
        }
        // The deque's own methods ride the JIT's native method lane (the
        // receiver checks above reject a foreign receiver exactly).
        for (name, op) in [
            ("append", OP_APPEND),
            ("appendleft", OP_APPENDLEFT),
            ("pop", OP_POP),
            ("popleft", OP_POPLEFT),
            ("__len__", OP_LEN),
            ("__bool__", OP_BOOL),
            ("__getitem__", OP_GETITEM),
            ("rotate", 0),
            ("iterator_next", OP_NEXT),
            ("reverse_iterator_next", OP_RNEXT),
        ] {
            if let Some(Object::Builtin(b)) = d.get(&DictKey(Object::from_static(name))) {
                crate::leaf_builtins::register_jit_method(b, op);
                if op == OP_LEN {
                    DEQUE_LEN.with(|c| c.set(Rc::as_ptr(b) as usize));
                }
            }
        }
    }
    if let Some(Object::Builtin(b)) = dict.borrow().get(&DictKey(Object::from_static("__iter__"))) {
        DEQUE_ITER.with(|c| c.set(Rc::as_ptr(b) as usize));
    }
    Rc::new(PyModule {
        name: "_weave_collections".to_owned(),
        filename: None,
        dict,
    })
}
