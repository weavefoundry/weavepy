//! The `_heapq` accelerator module — a faithful port of CPython's
//! `Modules/_heapqmodule.c`.
//!
//! WeavePy ships a verbatim pure-Python `heapq` (`stdlib/python/heapq.py`)
//! that ends with `from _heapq import *` (and the three `_*_max` helpers),
//! exactly like CPython's `Lib/heapq.py`. `test_heapq` builds a `C`/`Py`
//! pair via `import_fresh_module('heapq', fresh=['_heapq'])` /
//! `blocked=['_heapq']` and runs the whole stress/randomised suite against
//! both, asserting `fn.__module__` is `'_heapq'` for the C variant. So the
//! accelerator must exist *and* match CPython's algorithm bit-for-bit
//! (including the "list changed size during iteration" guard and the
//! tie-goes-right child selection).
//!
//! All comparisons route through the interpreter's rich-comparison machinery
//! (`op_compare(.., Py_LT)` == `PyObject_RichCompareBool(a, b, Py_LT)`), so a
//! heap of objects with a custom `__lt__` behaves identically to CPython.

use crate::sync::Rc;
use crate::sync::RefCell;

use crate::error::{index_error, runtime_error, type_error, RuntimeError};
use crate::import::ModuleCache;
use crate::object::{BuiltinFn, DictData, DictKey, Object, PyModule};
use weavepy_compiler::CompareKind;

pub fn build(_cache: &ModuleCache) -> Rc<PyModule> {
    let dict = Rc::new(RefCell::new(DictData::default()));
    {
        let mut d = dict.borrow_mut();
        d.insert(
            DictKey(Object::from_static("__name__")),
            Object::from_static("_heapq"),
        );
        d.insert(
            DictKey(Object::from_static("__doc__")),
            Object::from_static("Heap queue algorithm (a.k.a. priority queue)."),
        );
        let mut all: Vec<Object> = Vec::new();
        macro_rules! reg {
            ($name:literal, $f:expr) => {{
                reg!($name, $f, None::<crate::leaf_builtins::Fast>)
            }};
            ($name:literal, $f:expr, $fast:expr) => {{
                let b = Rc::new(BuiltinFn {
                    name: $name,
                    binds_instance: false,
                    call: Box::new($f),
                    call_kw: None,
                });
                if let Some(fast) = $fast {
                    crate::leaf_builtins::register_fast(&b, fast);
                }
                let f = Object::Builtin(b);
                crate::descr_registry::register_module(&f, "_heapq");
                d.insert(DictKey(Object::from_static($name)), f);
                // `from _heapq import *` only exports the public names.
                if !$name.starts_with('_') {
                    all.push(Object::from_static($name));
                }
            }};
        }
        reg!(
            "heappush",
            heappush,
            Some(heappush_fast as crate::leaf_builtins::Fast)
        );
        reg!(
            "heappop",
            heappop,
            Some(heappop_fast as crate::leaf_builtins::Fast)
        );
        reg!("heapify", heapify);
        reg!("heapreplace", heapreplace);
        reg!("heappushpop", heappushpop);
        // 3.14 (gh-130725): the max-heap family is public C API
        // (`heapq.heappush_max.__module__ == '_heapq'`, test_heapq
        // test_c_functions). The underscored aliases stay for callers of
        // the pre-3.14 private names.
        reg!("heappush_max", heappush_max);
        reg!("heappop_max", heappop_max);
        reg!("heapify_max", heapify_max);
        reg!("heapreplace_max", heapreplace_max);
        reg!("heappushpop_max", heappushpop_max);
        reg!("_heapify_max", heapify_max);
        reg!("_heapreplace_max", heapreplace_max);
        reg!("_heappop_max", heappop_max);
        d.insert(
            DictKey(Object::from_static("__all__")),
            Object::new_list(all),
        );
    }
    Rc::new(PyModule {
        name: "_heapq".to_owned(),
        filename: None,
        dict,
    })
}

/// The active interpreter published on this thread by the dispatch loop
/// (always present while a builtin runs), looked up only for a comparison
/// that may run Python: a heap of scalars never needs it.
fn interp() -> Result<&'static mut crate::Interpreter, RuntimeError> {
    let ptr = crate::vm_singletons::current_interpreter_ptr()
        .ok_or_else(|| type_error("_heapq: no active interpreter"))?;
    // SAFETY: published by the enclosing VM frame on this thread.
    Ok(unsafe { &mut *ptr })
}

/// The first argument must be a `list` (CPython requires `PyList_Check`).
fn heap_arg(args: &[Object]) -> Result<Rc<RefCell<Vec<Object>>>, RuntimeError> {
    match args.first() {
        Some(Object::List(l)) => Ok(l.clone()),
        _ => Err(type_error("heap argument must be a list")),
    }
}

/// `a < b` where the comparison consults no protocol: two native scalars
/// (see [`crate::native_scalar_compare`]), in line, or two exact tuples
/// [`tuple_item_lt`] settles. `None` for anything else.
#[inline(always)]
fn native_item_lt(a: &Object, b: &Object) -> Option<bool> {
    match crate::native_scalar_compare(a, b, CompareKind::Lt) {
        Some(lt) => Some(lt),
        None => tuple_item_lt(a, b),
    }
}

/// `a < b` for two exact tuples that differ first at a pair of native
/// scalars (`(priority, count, task)` entries, the usual heap item), or
/// that are equal throughout such pairs and differ in length. `None` for
/// anything else: a pair of items only their own comparison settles, and
/// a NaN, whose equality inside a tuple goes by identity. (Out of line:
/// the scalar comparison above is the sift loops' own.)
#[inline(never)]
fn tuple_item_lt(a: &Object, b: &Object) -> Option<bool> {
    let (Object::Tuple(x), Object::Tuple(y)) = (a, b) else {
        return None;
    };
    items_lt(x, y)
}

/// [`tuple_item_lt`] for two exact lists (`heapq.merge`'s `[value, order,
/// next]` entries), read under shared views: for callers that hold no
/// exclusive view of the heap, which may be one of them.
#[inline(never)]
fn list_item_lt(a: &Object, b: &Object) -> Option<bool> {
    let (Object::List(x), Object::List(y)) = (a, b) else {
        return None;
    };
    // SAFETY: views that run no code, ending with this call.
    let (x, y) = unsafe { (x.peek()?, y.peek()?) };
    items_lt(x, y)
}

/// The items' comparison [`tuple_item_lt`] and [`list_item_lt`] share.
#[inline(always)]
fn items_lt(x: &[Object], y: &[Object]) -> Option<bool> {
    for (p, q) in x.iter().zip(y.iter()) {
        if let (Object::Float(f), Object::Float(g)) = (p, q) {
            if f.is_nan() || g.is_nan() {
                return None;
            }
        }
        if !crate::native_scalar_compare(p, q, CompareKind::Eq)? {
            return crate::native_scalar_compare(p, q, CompareKind::Lt);
        }
    }
    Some(x.len() < y.len())
}

/// Another thread, or a comparison, changed the list meanwhile.
#[cold]
fn resized() -> RuntimeError {
    runtime_error("list changed size during iteration")
}

/// `heap[i]` and `heap[j]` swapped, if both are there.
fn swap(heap: &Rc<RefCell<Vec<Object>>>, i: usize, j: usize) -> Result<(), RuntimeError> {
    let mut h = heap.borrow_mut();
    if i.max(j) >= h.len() {
        return Err(resized());
    }
    h.swap(i, j);
    Ok(())
}

/// What is left to do for the item at a position: to go down to a leaf and
/// then back up as far as it belongs, or only the latter.
#[derive(Clone, Copy)]
enum Left {
    Down(usize),
    Up(usize),
}

/// As much of `left` as comparisons that run no code settle, for a caller
/// that has the list to itself: without the GIL another thread's push may
/// otherwise come in between, and this way the heap is one again when it
/// does. `None`: all of it. (With the GIL nothing comes in between, and
/// [`finish`] does everything.)
fn settle(h: &mut [Object], start: usize, mut left: Left, max_heap: bool) -> Option<Left> {
    if !crate::gil::free_threading_enabled() {
        return Some(left);
    }
    // Whether `h[i]` belongs above `h[j]`.
    let above = |h: &[Object], i: usize, j: usize| {
        if max_heap {
            native_item_lt(&h[j], &h[i])
        } else {
            native_item_lt(&h[i], &h[j])
        }
    };
    loop {
        match left {
            Left::Down(pos) => {
                if pos >= h.len() >> 1 {
                    left = Left::Up(pos);
                    continue;
                }
                let mut child = 2 * pos + 1;
                if child + 1 < h.len() {
                    match above(h, child, child + 1) {
                        Some(first) => child += usize::from(!first),
                        None => return Some(left),
                    }
                }
                h.swap(pos, child);
                left = Left::Down(child);
            }
            Left::Up(pos) => {
                if pos <= start {
                    return None;
                }
                let parent = (pos - 1) >> 1;
                match above(h, pos, parent) {
                    Some(true) => h.swap(pos, parent),
                    Some(false) => return None,
                    None => return Some(left),
                }
                left = Left::Up(parent);
            }
        }
    }
}

/// What [`settle`] left.
fn finish(
    heap: &Rc<RefCell<Vec<Object>>>,
    start: usize,
    left: Option<Left>,
    max_heap: bool,
) -> Result<(), RuntimeError> {
    match left {
        None => Ok(()),
        Some(Left::Down(pos)) => siftup(heap, start, pos, max_heap),
        Some(Left::Up(pos)) => siftdown(heap, start, pos, max_heap),
    }
}

/// `heap[i] < heap[j]`: in place for a pair [`native_item_lt`] settles
/// (which runs no code, so the heap can't change under it), else on
/// copies through the full comparison.
#[inline]
fn heap_lt(heap: &Rc<RefCell<Vec<Object>>>, i: usize, j: usize) -> Result<bool, RuntimeError> {
    // SAFETY: a view that runs no code, ending with the statement.
    let native = unsafe { heap.peek() }.and_then(|h| {
        let (x, y) = (h.get(i)?, h.get(j)?);
        // (Then any other pair that settles without code: named tuples,
        // tuples that nest.)
        native_item_lt(x, y)
            .or_else(|| list_item_lt(x, y))
            .or_else(|| {
                crate::plain_order_candidate(x)
                    .then(|| crate::plain_compare(x, y, CompareKind::Lt))
                    .flatten()
            })
    });
    if let Some(lt) = native {
        return Ok(lt);
    }
    let (a, b) = {
        let h = heap.borrow();
        match (h.get(i), h.get(j)) {
            (Some(a), Some(b)) => (a.clone(), b.clone()),
            _ => return Err(resized()),
        }
    };
    let interp = interp()?;
    // (Two plain instances: a pure-leaf `__lt__`, evaluated in place
    // ahead of the comparison's other layers, which test for natives.)
    if let (Object::Instance(_), Object::Instance(_)) = (&a, &b) {
        if let Some(lt) = interp.leaf_compare_dunder(&a, &b, CompareKind::Lt) {
            return Ok(lt);
        }
    }
    interp.op_compare(&a, &b, CompareKind::Lt)
}

/// `heap[i] < heap[j]` for a pair [`native_item_lt`] settles, and when it
/// holds, `heap[a]` and `heap[b]` swapped, under one view of the list: no
/// code runs, so nothing can change it meanwhile. `None`, touching
/// nothing, for any other pair.
#[inline]
fn native_lt_swap(
    heap: &Rc<RefCell<Vec<Object>>>,
    i: usize,
    j: usize,
    a: usize,
    b: usize,
) -> Option<bool> {
    // SAFETY: a view that runs no code, ending with this call.
    let h = unsafe { heap.peek_mut() }?;
    let lt = native_item_lt(h.get(i)?, h.get(j)?)?;
    if lt {
        h.swap(a, b);
    }
    Some(lt)
}

/// `siftdown` (CPython's confusingly named "move toward the root"): the item
/// at `pos` bubbles up past larger parents until it fits. `max_heap` flips the
/// comparison direction so the `_*_max` helpers build a max-heap.
fn siftdown(
    heap: &Rc<RefCell<Vec<Object>>>,
    startpos: usize,
    mut pos: usize,
    max_heap: bool,
) -> Result<(), RuntimeError> {
    let size = heap.borrow().len();
    if pos >= size {
        return Err(index_error("index out of range"));
    }
    while pos > startpos {
        let parentpos = (pos - 1) >> 1;
        // (Two native scalars, or tuples that differ at one: compared, and
        // swapped when out of order, under one view of the list.)
        let (x, y) = if max_heap {
            (parentpos, pos)
        } else {
            (pos, parentpos)
        };
        match native_lt_swap(heap, x, y, pos, parentpos) {
            Some(true) => {
                pos = parentpos;
                continue;
            }
            Some(false) => break,
            None => {}
        }
        // min-heap: `cur < parent`; max-heap: `parent < cur`.
        let cmp = if max_heap {
            heap_lt(heap, parentpos, pos)?
        } else {
            heap_lt(heap, pos, parentpos)?
        };
        if heap.borrow().len() != size {
            return Err(resized());
        }
        if !cmp {
            break;
        }
        swap(heap, pos, parentpos)?;
        pos = parentpos;
    }
    Ok(())
}

/// `siftup` (CPython's "move toward the leaves"): bubble the smaller (or, for a
/// max-heap, larger) child up until reaching a leaf, then `siftdown` to settle
/// (`startpos` is where the item was first).
fn siftup(
    heap: &Rc<RefCell<Vec<Object>>>,
    startpos: usize,
    mut pos: usize,
    max_heap: bool,
) -> Result<(), RuntimeError> {
    let endpos = heap.borrow().len();
    if pos >= endpos {
        return Err(index_error("index out of range"));
    }
    let limit = endpos >> 1;
    while pos < limit {
        let mut childpos = 2 * pos + 1;
        if childpos + 1 < endpos {
            // Pick the smaller child (min) / larger child (max); ties go right,
            // matching CPython's `childpos += (cmp ^ 1)`.
            let (x, y) = if max_heap {
                (childpos + 1, childpos)
            } else {
                (childpos, childpos + 1)
            };
            // (Two native scalars, or tuples that differ at one: compared
            // in place, nothing swapped.)
            // SAFETY: a view that runs no code, ending with the statement.
            let native = unsafe { heap.peek() }.and_then(|h| {
                let (a, b) = (h.get(x)?, h.get(y)?);
                native_item_lt(a, b).or_else(|| list_item_lt(a, b))
            });
            if let Some(cmp) = native {
                childpos += usize::from(!cmp);
                // SAFETY: as above; both positions are in the list.
                if let Some(h) = unsafe { heap.peek_mut() } {
                    h.swap(pos, childpos);
                    pos = childpos;
                    continue;
                }
                childpos -= usize::from(!cmp);
            }
            let cmp = if max_heap {
                heap_lt(heap, childpos + 1, childpos)?
            } else {
                heap_lt(heap, childpos, childpos + 1)?
            };
            childpos += usize::from(!cmp);
            if heap.borrow().len() != endpos {
                return Err(resized());
            }
        }
        swap(heap, pos, childpos)?;
        pos = childpos;
    }
    siftdown(heap, startpos, pos, max_heap)
}

fn heappush_impl(args: &[Object], max_heap: bool) -> Result<Object, RuntimeError> {
    let heap = heap_arg(args)?;
    let item = args
        .get(1)
        .cloned()
        .ok_or_else(|| type_error("heappush expected 2 arguments"))?;
    let left = {
        let mut h = heap.borrow_mut();
        h.push(item);
        let last = Left::Up(h.len() - 1);
        settle(&mut h, 0, last, max_heap)
    };
    finish(&heap, 0, left, max_heap)?;
    Ok(Object::None)
}

pub(super) fn heappush_native(args: &[Object]) -> Result<Object, RuntimeError> {
    heappush(args)
}

fn heappush(args: &[Object]) -> Result<Object, RuntimeError> {
    heappush_impl(args, false)
}

/// `heappush`'s leaf half: when every comparison the push makes (the new
/// item against each parent up its path) is one [`native_item_lt`]
/// settles, they're made first, touching nothing, and then the item goes
/// in; anything else declines untouched for the full body.
fn heappush_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::List(l), item] = args else {
        return None;
    };
    // SAFETY: the comparisons are native and the moves release nothing, so
    // nothing runs while the view lives.
    let h = unsafe { l.peek_mut() }?;
    let end = h.len();
    let mut pos = end;
    while pos > 0 {
        let parent = (pos - 1) >> 1;
        if !native_item_lt(item, &h[parent])? {
            break;
        }
        pos = parent;
    }
    h.push(item.clone());
    let mut at = end;
    while at > pos {
        let parent = (at - 1) >> 1;
        h.swap(at, parent);
        at = parent;
    }
    Some(Ok(Object::None))
}

/// `heappop`'s leaf half: the comparisons the pop makes (between the
/// children down the path `siftup` takes, then the last item against the
/// items it moved up) all on items still in their places, so they're made
/// first, touching nothing, when [`native_item_lt`] settles each; then
/// the items move. Anything else (an empty heap, which raises) declines
/// untouched.
fn heappop_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::List(l)] = args else {
        return None;
    };
    // SAFETY: as `heappush_fast`'s; the popped item leaves with the result.
    let h = unsafe { l.peek_mut() }?;
    let n = h.len();
    if n <= 1 {
        return h.pop().map(Ok);
    }
    let end = n - 1;
    // The path down from the root: at each step the smaller child (ties
    // go right).
    let mut path = [0usize; 64];
    let mut m = 0;
    let mut pos = 0;
    while pos < end >> 1 {
        let mut c = 2 * pos + 1;
        if c + 1 < end && !native_item_lt(&h[c], &h[c + 1])? {
            c += 1;
        }
        pos = c;
        m += 1;
        *path.get_mut(m)? = c;
    }
    // The last item climbs back past each moved-up item it's below.
    let mut stop = m;
    while stop > 0 && native_item_lt(&h[end], &h[path[stop]])? {
        stop -= 1;
    }
    let last = h.pop()?;
    let out = std::mem::replace(&mut h[0], Object::None);
    for k in 0..stop {
        h.swap(path[k], path[k + 1]);
    }
    h[path[stop]] = last;
    Some(Ok(out))
}

fn heappop_impl(args: &[Object], max_heap: bool) -> Result<Object, RuntimeError> {
    let heap = heap_arg(args)?;
    let (returnitem, left) = {
        let mut h = heap.borrow_mut();
        let Some(lastelt) = h.pop() else {
            return Err(index_error("index out of range"));
        };
        if h.is_empty() {
            return Ok(lastelt);
        }
        let first = std::mem::replace(&mut h[0], lastelt);
        (first, settle(&mut h, 0, Left::Down(0), max_heap))
    };
    finish(&heap, 0, left, max_heap)?;
    Ok(returnitem)
}

fn heappop(args: &[Object]) -> Result<Object, RuntimeError> {
    heappop_impl(args, false)
}

fn heapreplace_impl(args: &[Object], max_heap: bool) -> Result<Object, RuntimeError> {
    let heap = heap_arg(args)?;
    let item = args
        .get(1)
        .cloned()
        .ok_or_else(|| type_error("heapreplace expected 2 arguments"))?;
    let (returnitem, left) = {
        let mut h = heap.borrow_mut();
        if h.is_empty() {
            return Err(index_error("index out of range"));
        }
        let first = std::mem::replace(&mut h[0], item);
        (first, settle(&mut h, 0, Left::Down(0), max_heap))
    };
    finish(&heap, 0, left, max_heap)?;
    Ok(returnitem)
}

fn heapreplace(args: &[Object]) -> Result<Object, RuntimeError> {
    heapreplace_impl(args, false)
}

fn heappushpop_impl(args: &[Object], max_heap: bool) -> Result<Object, RuntimeError> {
    let heap = heap_arg(args)?;
    let item = args
        .get(1)
        .cloned()
        .ok_or_else(|| type_error("heappushpop expected 2 arguments"))?;
    let replaces = |top: &Object, item: &Object| {
        // Only when `heap[0] < item` (min-heap) / `item < heap[0]`
        // (max-heap), else `item` is the extreme and is returned untouched.
        if max_heap {
            (native_item_lt(item, top), item.clone(), top.clone())
        } else {
            (native_item_lt(top, item), top.clone(), item.clone())
        }
    };
    let (returnitem, left) = {
        let mut h = heap.borrow_mut();
        let Some(top) = h.first() else {
            return Ok(item);
        };
        let replace = match replaces(top, &item) {
            (Some(lt), ..) => lt,
            (None, a, b) => {
                drop(h);
                let lt = interp()?.op_compare(&a, &b, CompareKind::Lt)?;
                h = heap.borrow_mut();
                lt
            }
        };
        if !replace {
            return Ok(item);
        }
        // bpo-39421: the comparison above may have run arbitrary Python
        // (`__lt__`) that mutated — even cleared — the heap. CPython
        // re-checks the size here and raises rather than indexing a
        // now-empty list.
        if h.is_empty() {
            return Err(index_error("list index out of range"));
        }
        let first = std::mem::replace(&mut h[0], item);
        (first, settle(&mut h, 0, Left::Down(0), max_heap))
    };
    finish(&heap, 0, left, max_heap)?;
    Ok(returnitem)
}

fn heappushpop(args: &[Object]) -> Result<Object, RuntimeError> {
    heappushpop_impl(args, false)
}

fn heapify_impl(args: &[Object], max_heap: bool) -> Result<Object, RuntimeError> {
    let heap = heap_arg(args)?;
    // Transform bottom-up: the largest index with a child is n//2 - 1.
    let mut next = heap.borrow().len() / 2;
    while next > 0 {
        let mut left = Some(Left::Down(next - 1));
        if crate::gil::free_threading_enabled() {
            let mut h = heap.borrow_mut();
            while next > 0 {
                left = settle(&mut h, next - 1, Left::Down(next - 1), max_heap);
                if left.is_some() {
                    break;
                }
                next -= 1;
            }
            if next == 0 {
                break;
            }
        }
        finish(&heap, next - 1, left, max_heap)?;
        next -= 1;
    }
    Ok(Object::None)
}

fn heapify(args: &[Object]) -> Result<Object, RuntimeError> {
    heapify_impl(args, false)
}

fn heapify_max(args: &[Object]) -> Result<Object, RuntimeError> {
    heapify_impl(args, true)
}

fn heapreplace_max(args: &[Object]) -> Result<Object, RuntimeError> {
    heapreplace_impl(args, true)
}

fn heappop_max(args: &[Object]) -> Result<Object, RuntimeError> {
    heappop_impl(args, true)
}

fn heappush_max(args: &[Object]) -> Result<Object, RuntimeError> {
    heappush_impl(args, true)
}

fn heappushpop_max(args: &[Object]) -> Result<Object, RuntimeError> {
    heappushpop_impl(args, true)
}
