//! Steps of native adapters over other native iterators where none of it
//! runs code: `chain(chain(xs), ys)`, `zip(chain(xs, ys), zs)`, `tee` and
//! `zip_longest` of a `chain`, `chain(reversed(xs), enumerate(ys))`.
//!
//! The steps in the parent module take an adapter over plain sequence
//! cursors, each kind by the cheapest way there is. An adapter over any
//! other native iterator went from one of those to the next, was declined
//! by each of them, and was stepped by the general step in the end, once
//! for every layer of it. Here a source is stepped by whatever steps it, to
//! any (small) depth.
//!
//! Every step answers `None` where it can't be taken here, with nothing
//! consumed or what it took put back (`zip` holds it, the others put it
//! ahead of their source: see [`super::put_ahead`]), `Some(None)` at the
//! iterator's end, and else `Some(Some(item))`. An end may be asked for
//! again, and is found again.

use super::{
    callback_runs_code, chain_pure_next, cursor_advance, cursor_peek, dict_cursor_end,
    held_elsewhere, machine_step, pair_result, plain_value, pure_callback_maybe, put_ahead,
    quiet_item, quiet_source_step, scalar_truth,
};
use crate::object::{LazyIterKind, Object, PyIterator, PyLazyIter};
use crate::sync::{Rc, RefCell};
use crate::Interpreter;

/// How many adapters deep a step goes. (Anything deeper, and a chain that
/// has come to step itself, is the general step's.)
const DEPTH: u32 = 6;

/// Whether letting go of `v`, an item, runs no code.
pub(crate) fn dies_quietly(v: &Object) -> bool {
    quiet_item(v) || held_elsewhere(v)
}

/// Whether every item of a sequence that dies does so quietly.
fn items_quiet(items: &[Object]) -> bool {
    items.iter().all(dies_quietly)
}

/// Whether `cur` has no item left, and the step that finds that out runs
/// no code, whatever it lets go of.
pub(crate) fn ends_quietly(cur: &PyIterator) -> bool {
    match cur {
        PyIterator::List {
            items,
            index,
            owner: None,
        } => {
            // SAFETY: a read that runs no code (so are those below).
            unsafe { items.peek() }.is_some_and(|xs| {
                *index >= xs.len() && (Rc::strong_count(items) > 1 || items_quiet(xs))
            })
        }
        PyIterator::Reversed {
            items,
            index,
            owner: None,
        } => unsafe { items.peek() }.is_some_and(|xs| {
            (*index < 0 || *index as usize >= xs.len())
                && (Rc::strong_count(items) > 1 || items_quiet(xs))
        }),
        PyIterator::Tuple { items, index } => {
            *index >= items.len()
                && (crate::object::SharedTuple::strong_count(items) > 1 || items_quiet(items))
        }
        PyIterator::Set { set, index, len } => {
            Rc::strong_count(set) > 1
                && unsafe { set.peek() }
                    .is_some_and(|s| s.len() == *len && s.get_index(*index).is_none())
        }
        PyIterator::Range { .. } | PyIterator::Str { .. } | PyIterator::Bytes { .. } => {
            cur.plain_at_end()
        }
        // (A subclass's instance that something else holds too.)
        PyIterator::KeepAlive { inner, owner } => {
            owner.as_ref().is_none_or(|o| {
                o.strong_word().is_some_and(|w| {
                    // SAFETY: a counted variant's word, live while `o` is.
                    unsafe { &*w }.load(std::sync::atomic::Ordering::Relaxed) > 1
                })
            }) && unsafe { inner.peek() }.is_some_and(ends_quietly)
        }
        _ => false,
    }
}

/// The next step of a native cursor.
pub(crate) fn cursor_step(c: &Rc<RefCell<PyIterator>>) -> Option<Option<Object>> {
    // SAFETY: nothing below runs code; the view ends with this call (an
    // `enumerate`'s or a shared cursor's own cursor is a distinct cell).
    let cur = unsafe { c.peek_mut() }?;
    if let Some(v) = cur.pure_next() {
        return Some(Some(v));
    }
    if let Some(v) = cur.pure_peek() {
        cur.pure_skip();
        return Some(Some(v));
    }
    match cur {
        PyIterator::DictKeys { .. } => match Interpreter::core_dict_next_item(cur) {
            Some(v) => Some(Some(v)),
            None => dict_cursor_end(cur).then_some(None),
        },
        PyIterator::Enumerate {
            inner,
            count,
            count_big: None,
        } => {
            let next = count.checked_add(1)?;
            let Some(v) = cursor_step(inner)? else {
                return Some(None);
            };
            let i = std::mem::replace(count, next);
            Some(Some(Object::new_tuple_array([Object::Int(i), v])))
        }
        PyIterator::Shared(inner) => cursor_step(inner),
        _ if ends_quietly(cur) => {
            let end = cur.next_value();
            debug_assert!(end.is_none());
            Some(None)
        }
        _ => None,
    }
}

/// Whether letting go of `o` runs no code: something else holds it too, or
/// it's a scalar, or a native iterator all of whose parts are such.
pub(crate) fn drops_quietly(o: &Object) -> bool {
    fn cursor(c: &Rc<RefCell<PyIterator>>) -> bool {
        if Rc::strong_count(c) > 1 {
            return true;
        }
        // SAFETY: reads that run no code, ending with this call.
        match unsafe { c.peek() } {
            Some(PyIterator::Tuple { items, .. }) => {
                crate::object::SharedTuple::strong_count(items) > 1 || items_quiet(items)
            }
            Some(
                PyIterator::List {
                    items, owner: None, ..
                }
                | PyIterator::Reversed {
                    items, owner: None, ..
                },
            ) => {
                Rc::strong_count(items) > 1
                    || unsafe { items.peek() }.is_some_and(|xs| items_quiet(xs))
            }
            Some(PyIterator::Range { .. } | PyIterator::Str { .. } | PyIterator::Bytes { .. }) => {
                true
            }
            Some(PyIterator::DictKeys {
                dict,
                owner: None,
                odict: None,
                ..
            }) => dict.as_ref().is_none_or(|d| Rc::strong_count(d) > 1),
            Some(PyIterator::Set { set, .. }) => Rc::strong_count(set) > 1,
            Some(PyIterator::Enumerate { inner, .. } | PyIterator::Shared(inner)) => cursor(inner),
            _ => false,
        }
    }
    fn go(o: &Object, depth: u32) -> bool {
        if plain_value(o) || held_elsewhere(o) {
            return true;
        }
        let Some(depth) = depth.checked_sub(1) else {
            return false;
        };
        let all = |xs: &[Object]| xs.iter().all(|x| go(x, depth));
        let maybe = |x: &Option<Object>| x.as_ref().is_none_or(|x| go(x, depth));
        match o {
            Object::Range(_) => true,
            Object::Tuple(t) => all(t),
            // SAFETY: reads that run no code, ending with this call (so are
            // those below).
            Object::List(l) => unsafe { l.peek() }.is_some_and(|xs| all(xs)),
            Object::Iter(c) => cursor(c),
            Object::LazyIter(l) => match unsafe { l.state.peek() } {
                Some(LazyIterKind::Chain { source, active }) => maybe(source) && maybe(active),
                Some(
                    LazyIterKind::Islice { source, .. } | LazyIterKind::Enumerate { source, .. },
                ) => go(source, depth),
                Some(LazyIterKind::Count { current, step }) => {
                    plain_value(current) && plain_value(step)
                }
                Some(LazyIterKind::Repeat { obj, .. }) => go(obj, depth),
                Some(LazyIterKind::Cycle { source, saved, .. }) => {
                    maybe(source)
                        && (Rc::strong_count(saved) > 1
                            || unsafe { saved.peek() }.is_some_and(|xs| all(xs)))
                }
                Some(LazyIterKind::Zip {
                    iters,
                    result,
                    spare,
                    held,
                    ..
                }) => {
                    let row = |t: &Option<crate::object::SharedTuple>| {
                        t.as_ref().is_none_or(|t| {
                            crate::object::SharedTuple::strong_count(t) > 1 || all(t)
                        })
                    };
                    all(iters) && all(held) && row(result) && row(spare)
                }
                Some(LazyIterKind::ZipLongest {
                    iters, fillvalue, ..
                }) => iters.iter().all(maybe) && go(fillvalue, depth),
                Some(LazyIterKind::Pairwise { source, old }) => maybe(source) && maybe(old),
                Some(LazyIterKind::Batched { source, .. }) => maybe(source),
                Some(LazyIterKind::Compress { data, selectors }) => {
                    go(data, depth) && go(selectors, depth)
                }
                Some(LazyIterKind::Accumulate {
                    source,
                    func,
                    total,
                    initial,
                }) => go(source, depth) && maybe(func) && maybe(total) && maybe(initial),
                Some(
                    LazyIterKind::Filter { func, source }
                    | LazyIterKind::FilterFalse { func, source }
                    | LazyIterKind::StarMap { func, source }
                    | LazyIterKind::TakeWhile { func, source, .. }
                    | LazyIterKind::DropWhile { func, source, .. },
                ) => go(func, depth) && go(source, depth),
                Some(LazyIterKind::Map { func, iters, .. }) => go(func, depth) && all(iters),
                Some(LazyIterKind::Ahead { item, rest }) => maybe(item) && go(rest, depth),
                _ => false,
            },
            // (A deque's or an array's iterator, by what it holds.)
            Object::Instance(it)
                if crate::stdlib::collections_native::is_deque_iter(it)
                    || crate::stdlib::struct_mod::is_array_iter(it) =>
            {
                unsafe { it.slots.peek() }
                    .is_some_and(|slots| slots.iter().all(|(_, v)| go(v, depth)))
            }
            _ => false,
        }
    }
    go(o, DEPTH)
}

/// `iter(o)` of a built-in container or a native iterator, which runs no
/// code; `o` back for anything else.
fn iter_of(o: Object) -> Result<Object, Object> {
    match o {
        Object::Iter(_) | Object::LazyIter(_) => Ok(o),
        Object::List(_)
        | Object::Tuple(_)
        | Object::Range(_)
        | Object::Str(_)
        | Object::Bytes(_)
        | Object::Dict(_)
        | Object::DictView(_)
        | Object::Set(_)
        | Object::FrozenSet(_) => match o.make_iter() {
            Ok(it) => Ok(Object::Iter(Rc::new(RefCell::new(it)))),
            Err(_) => Err(o),
        },
        _ => Err(o),
    }
}

/// Whether no step of `src` is ever taken here, so that a step which takes
/// other sources first needn't begin: a generator, or a `map` or `filter`
/// whose callback runs code.
fn never_steps(src: &Object) -> bool {
    match src {
        Object::Generator(_) => true,
        Object::LazyIter(l) => {
            // SAFETY: a read that runs no code, ending with this call.
            match unsafe { l.state.peek() } {
                Some(LazyIterKind::Map { func, .. } | LazyIterKind::Filter { func, .. }) => {
                    callback_runs_code(func)
                }
                Some(LazyIterKind::CallIter { .. }) | None => true,
                _ => false,
            }
        }
        _ => false,
    }
}

/// The next step of an array's, a deque's or an element's iterator.
#[inline(never)]
fn instance_step(inst: &Rc<crate::types::PyInstance>) -> Option<Option<Object>> {
    use crate::stdlib::collections_native::{deque_for_step, DequeStep};
    use crate::stdlib::elementtree_native::{for_step, ForStep};
    use crate::stdlib::struct_mod::{array_for_step, is_array_iter, ArrayStep};
    // (An end is the iterator's own full step's while something else holds
    // it: it remembers that it came to it.)
    let last = Rc::strong_count(inst) == 1;
    if is_array_iter(inst) {
        return match array_for_step(inst, false) {
            ArrayStep::Item(v) => Some(Some(v)),
            _ => None,
        };
    }
    match deque_for_step(inst) {
        DequeStep::Item(v) => return Some(Some(v)),
        DequeStep::End if last => return Some(None),
        DequeStep::End => return None,
        DequeStep::Other => {}
    }
    match for_step(inst) {
        ForStep::Item(v) => Some(Some(v)),
        ForStep::End if last => Some(None),
        _ => None,
    }
}

/// Whether `it` gives its next item only by a step of its own, which
/// [`Interpreter::quiet_step`] may take: another adapter, a deque's or an
/// array's iterator, or an `enumerate`'s. (A plain cursor's item is read
/// where it is.)
pub(super) fn steps_whole(it: &Object) -> bool {
    match it {
        Object::LazyIter(_) => true,
        Object::Iter(c) => super::taken_whole(c),
        Object::Instance(inst) => {
            steps_quietly(it)
                || (!inst.cls_raw().flags.is_builtin && Interpreter::steps_by_leaf(inst))
        }
        _ => false,
    }
}

/// Whether [`Interpreter::quiet_step`] takes `it`'s steps, or most of them:
/// a native iterator that calls nothing.
pub(crate) fn steps_quietly(it: &Object) -> bool {
    match it {
        Object::Iter(_) => true,
        Object::LazyIter(l) => !super::lazy_calls_python(l),
        Object::Instance(inst) => {
            crate::stdlib::struct_mod::is_array_iter(inst)
                || crate::stdlib::collections_native::is_deque_iter(inst)
        }
        _ => false,
    }
}

impl Interpreter {
    /// The next step of `it`, an adapter's source.
    pub(crate) fn quiet_step(&self, it: &Object) -> Option<Option<Object>> {
        match it {
            Object::Iter(c) => match cursor_step(c) {
                // (A file's next line waiting in its buffer.)
                None => quiet_source_step(it).map(Some),
                r => r,
            },
            Object::LazyIter(l) => self.nested_core_next(l),
            Object::Instance(inst) => match instance_step(inst) {
                // (A Python `__next__` that evaluates frameless; an end that
                // would store is the full call's.)
                None if !(inst.cls_raw().flags.is_builtin || steps_quietly(it)) => {
                    self.leaf_python_step_with(it, inst, false)
                }
                r => r,
            },
            _ => None,
        }
    }

    /// [`Self::iter_next`] of an iterator that a native loop drives: a step
    /// that runs no code taken in place, any other by the general one.
    #[inline]
    pub(crate) fn iter_next_in_place(
        &mut self,
        it: &Object,
        globals: &Rc<RefCell<crate::object::DictData>>,
    ) -> Result<Option<Object>, crate::error::RuntimeError> {
        // (An end is the general step's, which marks the iterator.)
        match self.quiet_step(it) {
            Some(Some(v)) => Ok(Some(v)),
            _ => self.iter_next(it, globals),
        }
    }

    /// [`Self::lazy_core_next`] of an adapter that is another's source, out
    /// of line, down to [`DEPTH`] of them.
    #[inline(never)]
    pub(super) fn nested_core_next(&self, l: &Rc<PyLazyIter>) -> Option<Option<Object>> {
        let depth = self.quiet_depth.get();
        if depth >= DEPTH {
            return None;
        }
        self.quiet_depth.set(depth + 1);
        let r = self.lazy_core_next(l);
        self.quiet_depth.set(depth);
        r
    }

    /// The items of an adapter over another one into `out`, for as long as no
    /// step runs code: whether that was all of them. (A `chain`'s sources and
    /// those of a `map` have drains of their own.)
    #[inline]
    pub(super) fn quiet_drain(&self, l: &Rc<PyLazyIter>, out: &mut Vec<Object>) -> bool {
        // SAFETY: a read that runs no code, ending with the match.
        let nested = match unsafe { l.state.peek() } {
            Some(
                LazyIterKind::Filter { source, .. }
                | LazyIterKind::FilterFalse { source, .. }
                | LazyIterKind::TakeWhile { source, .. }
                | LazyIterKind::Islice { source, .. }
                | LazyIterKind::Enumerate { source, .. }
                | LazyIterKind::Pairwise {
                    source: Some(source),
                    ..
                },
            ) => steps_whole(source),
            Some(LazyIterKind::Zip { iters, .. }) => iters.iter().any(steps_whole),
            Some(LazyIterKind::ZipLongest { iters, .. }) => iters.iter().flatten().any(steps_whole),
            _ => false,
        };
        nested && self.quiet_items(l, out)
    }

    /// [`Self::quiet_drain`]'s loop.
    #[inline(never)]
    fn quiet_items(&self, l: &Rc<PyLazyIter>, out: &mut Vec<Object>) -> bool {
        loop {
            match self.nested_core_next(l) {
                Some(Some(v)) => out.push(v),
                Some(None) => return true,
                None => return false,
            }
        }
    }

    /// The items of `inner`, the adapter that the `chain` `l` is at, into
    /// `out`: whether that was all of them, and the chain has let go of it.
    #[inline(never)]
    pub(super) fn quiet_source_drain(
        &self,
        l: &Rc<PyLazyIter>,
        inner: &Rc<PyLazyIter>,
        out: &mut Vec<Object>,
    ) -> bool {
        if !self.quiet_items(inner, out) {
            return false;
        }
        // SAFETY: nothing here runs code; the view ends with this call.
        let Some(LazyIterKind::Chain { active, .. }) = (unsafe { l.state.peek_mut() }) else {
            return false;
        };
        match active {
            // (Held by the caller too.)
            Some(Object::LazyIter(a)) if Rc::ptr_eq(a, inner) => {
                let old = active.take();
                drop(old);
                true
            }
            _ => false,
        }
    }

    /// The next items of a two-source `zip` over another adapter, for a loop
    /// that unpacks them: no tuple. `None` for a step the general one takes,
    /// which finds the first item held.
    #[cfg(feature = "jit")]
    #[inline(never)]
    pub(crate) fn quiet_pair(&self, l: &Rc<PyLazyIter>) -> Option<(Object, Object)> {
        // SAFETY: as in `quiet_adapter`.
        let LazyIterKind::Zip { iters, held, .. } = (unsafe { l.state.peek_mut() })? else {
            return None;
        };
        let [a, b] = &iters[..] else {
            return None;
        };
        if !(steps_whole(a) || steps_whole(b)) || !held.is_empty() || never_steps(b) {
            return None;
        }
        let v = self.quiet_step(a)??;
        if let Some(Some(w)) = self.quiet_step(b) {
            return Some((v, w));
        }
        held.push(v);
        None
    }

    /// The next step of an adapter whose sources aren't all plain sequence
    /// cursors (see the module's documentation).
    #[inline(never)]
    pub(super) fn quiet_adapter(&self, l: &Rc<PyLazyIter>) -> Option<Option<Object>> {
        // SAFETY: nothing below runs code, and a source is a cell of its
        // own (a chain that has come to step itself finds the depth's end,
        // where nothing has changed); the view ends with this call.
        let st = unsafe { l.state.peek_mut() }?;
        match st {
            LazyIterKind::Chain { source, active } => self.quiet_chain(source, active),
            LazyIterKind::Islice {
                source,
                next_idx,
                pos,
                stop,
                step,
                done,
            } => {
                if *done {
                    return Some(None);
                }
                // (`islice_next`'s order: the skipped items, then the stop.)
                let item = loop {
                    let skipping = *pos < *next_idx;
                    if !skipping && stop.is_some_and(|s| *pos >= s) {
                        break None;
                    }
                    let Some(v) = self.quiet_step(source)? else {
                        break None;
                    };
                    if skipping && !dies_quietly(&v) {
                        put_ahead(source, v);
                        return None;
                    }
                    *pos += 1;
                    if !skipping {
                        break Some(v);
                    }
                    self.release_item(v);
                };
                if item.is_some() {
                    let next = next_idx.saturating_add(*step);
                    *next_idx = stop.map_or(next, |s| next.min(s));
                } else {
                    if !drops_quietly(source) {
                        return None;
                    }
                    *done = true;
                    let old = std::mem::replace(source, Object::None);
                    drop(old);
                }
                Some(item)
            }
            LazyIterKind::Cycle {
                source,
                saved,
                index,
                firstpass,
            } => {
                if let Some(src) = source {
                    if let Some(v) = self.quiet_step(src)? {
                        if !*firstpass {
                            // SAFETY: as above.
                            unsafe { saved.peek_mut() }?.push(v.clone());
                        }
                        return Some(Some(v));
                    }
                    if !drops_quietly(src) {
                        return None;
                    }
                    let old = source.take();
                    drop(old);
                }
                // SAFETY: as above.
                let items = unsafe { saved.peek() }?;
                let Some(last) = items.len().checked_sub(1) else {
                    return Some(None);
                };
                let i = (*index).min(last);
                *index = if i == last { 0 } else { i + 1 };
                Some(Some(items[i].clone()))
            }
            LazyIterKind::Zip {
                iters,
                strict,
                result,
                spare,
                held,
                ..
            } => {
                let (first, rest) = iters.split_first()?;
                if !held.is_empty() || rest.iter().any(never_steps) {
                    return None;
                }
                let Some(v) = self.quiet_step(first)? else {
                    // (A strict one's other sources are the general step's
                    // to ask.)
                    return (!*strict).then_some(None);
                };
                if let [second] = rest {
                    let Some(Some(w)) = self.quiet_step(second) else {
                        held.push(v);
                        return None;
                    };
                    return pair_result(result, spare, v, w).map(Some);
                }
                held.push(v);
                for src in rest {
                    held.push(self.quiet_step(src)??);
                }
                Some(Some(Object::new_tuple(std::mem::take(held))))
            }
            LazyIterKind::ZipLongest {
                iters,
                fillvalue,
                numactive,
            } => {
                if iters.is_empty() || *numactive == 0 {
                    return Some(None);
                }
                if iters.iter().flatten().any(never_steps) {
                    return None;
                }
                let mut row = Vec::with_capacity(iters.len());
                for k in 0..iters.len() {
                    let stepped = match &iters[k] {
                        None => Some(None),
                        Some(src) => match self.quiet_step(src) {
                            Some(None) if !drops_quietly(src) => None,
                            r => r,
                        },
                    };
                    match stepped {
                        Some(Some(v)) => row.push(v),
                        Some(None) => {
                            let ended = iters[k].take();
                            if ended.is_some() {
                                *numactive -= 1;
                                if *numactive == 0 {
                                    // (Every source ahead of it had ended.)
                                    iters[k] = ended;
                                    return Some(None);
                                }
                            }
                            row.push(fillvalue.clone());
                        }
                        None => {
                            for (slot, v) in iters.iter_mut().zip(row) {
                                if let Some(src) = slot {
                                    put_ahead(src, v);
                                }
                            }
                            return None;
                        }
                    }
                }
                Some(Some(Object::new_tuple(row)))
            }
            LazyIterKind::TeeBranch { block, index } => {
                if *index == crate::object::TEE_BLOCK && !super::tee_moves_on(block, index) {
                    return None;
                }
                // SAFETY: as above.
                let LazyIterKind::TeeBlock {
                    source,
                    items,
                    busy: false,
                    ..
                } = unsafe { block.state.peek_mut() }?
                else {
                    return None;
                };
                let v = match items.get(*index) {
                    Some(v) => v.clone(),
                    None => {
                        let Some(v) = self.quiet_step(source)? else {
                            return Some(None);
                        };
                        items.push(v.clone());
                        v
                    }
                };
                *index += 1;
                Some(Some(v))
            }
            LazyIterKind::Pairwise { source, old } => {
                let Some(src) = source.as_ref() else {
                    return Some(None);
                };
                // (The first item is kept before the second is asked for,
                // as the general step keeps it.)
                if old.is_none() {
                    *old = self.quiet_step(src)?;
                }
                if old.is_some() {
                    if let Some(new) = self.quiet_step(src)? {
                        let prev = old.replace(new.clone())?;
                        return Some(Some(Object::new_tuple_array([prev, new])));
                    }
                }
                if !(old.as_ref().is_none_or(drops_quietly) && drops_quietly(src)) {
                    return None;
                }
                let done = (source.take(), old.take());
                drop(done);
                Some(None)
            }
            LazyIterKind::Compress { data, selectors } => {
                if never_steps(selectors) {
                    return None;
                }
                loop {
                    let Some(v) = self.quiet_step(data)? else {
                        return Some(None);
                    };
                    let Some(Some(s)) = self.quiet_step(selectors) else {
                        put_ahead(data, v);
                        return None;
                    };
                    match scalar_truth(&s) {
                        Some(true) => return Some(Some(v)),
                        Some(false) if dies_quietly(&v) => self.release_item(v),
                        _ => {
                            put_ahead(data, v);
                            put_ahead(selectors, s);
                            return None;
                        }
                    }
                }
            }
            LazyIterKind::Filter { func, source } => self.quiet_filter(func, source, true),
            LazyIterKind::FilterFalse { func, source } => self.quiet_filter(func, source, false),
            LazyIterKind::TakeWhile {
                func,
                source,
                stopped,
            } => {
                if *stopped {
                    return Some(None);
                }
                if callback_runs_code(func) || !pure_callback_maybe(func) {
                    return None;
                }
                let Some(v) = self.quiet_step(source)? else {
                    return Some(None);
                };
                match self.quiet_verdict(func, &v) {
                    Some(true) => Some(Some(v)),
                    Some(false) if dies_quietly(&v) => {
                        *stopped = true;
                        self.release_item(v);
                        Some(None)
                    }
                    _ => {
                        put_ahead(source, v);
                        None
                    }
                }
            }
            LazyIterKind::Ahead { item, rest } => match item.take() {
                Some(v) => Some(Some(v)),
                None => self.quiet_step(rest),
            },
            LazyIterKind::Repeat { .. } => machine_step(st),
            _ => None,
        }
    }

    /// `chain`'s step.
    fn quiet_chain(
        &self,
        source: &mut Option<Object>,
        active: &mut Option<Object>,
    ) -> Option<Option<Object>> {
        // (From one plain sequence to the next, in the spent cursor's cell.)
        if matches!(active, None | Some(Object::Iter(_))) {
            if let Some(v) = chain_pure_next(source, active) {
                return Some(Some(v));
            }
        }
        loop {
            if let Some(a) = active.as_ref() {
                if let Some(v) = self.quiet_step(a)? {
                    return Some(Some(v));
                }
                if !drops_quietly(a) {
                    return None;
                }
                let old = active.take();
                drop(old);
            }
            let Some(src) = source.as_mut() else {
                return Some(None);
            };
            // A cursor's next iterable is looked at before it's taken; one
            // from any other source that isn't iterated here goes back.
            if let Object::Iter(c) = &*src {
                if let Some(next) = cursor_peek(c) {
                    let it = iter_of(next).ok()?;
                    cursor_advance(c)?;
                    *active = Some(it);
                    continue;
                }
            }
            match self.quiet_step(src)? {
                Some(next) => match iter_of(next) {
                    Ok(it) => *active = Some(it),
                    Err(next) => {
                        put_ahead(src, next);
                        return None;
                    }
                },
                None => {
                    if !drops_quietly(src) {
                        return None;
                    }
                    let old = source.take();
                    drop(old);
                    return Some(None);
                }
            }
        }
    }

    /// The step of a `filter` (`want`), or of a `filterfalse`.
    fn quiet_filter(
        &self,
        func: &Object,
        source: &mut Object,
        want: bool,
    ) -> Option<Option<Object>> {
        if !matches!(func, Object::None) && (callback_runs_code(func) || !pure_callback_maybe(func))
        {
            return None;
        }
        loop {
            let Some(v) = self.quiet_step(source)? else {
                return Some(None);
            };
            let verdict = match func {
                Object::None => scalar_truth(&v),
                f => self.quiet_verdict(f, &v),
            };
            match verdict {
                Some(keep) if keep == want => return Some(Some(v)),
                Some(_) if dies_quietly(&v) => self.release_item(v),
                _ => {
                    put_ahead(source, v);
                    return None;
                }
            }
        }
    }

    /// The truth of `func(v)`, where neither runs code.
    fn quiet_verdict(&self, func: &Object, v: &Object) -> Option<bool> {
        scalar_truth(&self.pure_callback_fn(func, std::slice::from_ref(v), false)?)
    }
}
