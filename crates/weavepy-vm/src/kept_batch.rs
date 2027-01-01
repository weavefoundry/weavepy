//! Callbacks in a row: a native driver's calls of one Python function
//! (`list(map(f, xs))`, `sorted(xs, key=f)`), run in the activation kept
//! for its code (see `Interpreter::lean_callback`) without putting it back
//! between them. Each call costs its arguments' moves, a fresh native state
//! and the release of its locals; taking the activation, binding the
//! function and setting up the switch happen once.

use super::{
    borrowed_rc, frame_jit, gc_trace, Cells, CoreSwitch, DictData, Frame, Interpreter, KeptRun,
    LeanAct, Object, PyFunction, QuietShell, Rc, RefCell, RuntimeError,
};

/// What a driver does with a callback's result.
pub(crate) enum Took<const N: usize> {
    /// Took it: the next call's arguments.
    Next([Object; N]),
    /// Took it, and there is no next call to make here.
    Last,
    /// Left it, for the slow way.
    Left(Object),
}

/// What an adapter does with its callback's answer for an item.
#[derive(Clone, Copy)]
enum Test {
    /// Keeps the item if the answer is this one (`filter`, `filterfalse`).
    Keep(bool),
    /// Keeps it if so, and ends otherwise (`takewhile`).
    While,
    /// Drops it if so, and keeps it and the rest otherwise (`dropwhile`).
    Until,
    /// A `dropwhile` that asks no more.
    Past,
}

/// What an adapter makes of the items of the one it's over.
#[derive(Clone, Copy)]
enum Hand {
    /// `enumerate`'s pairs.
    Count,
    /// `islice`'s, up to its end.
    Slice,
    /// `zip`'s rows, the last item of each.
    Pair,
    /// The items as they are (`chain`).
    On,
}

/// The next item of `src`, by a step that runs no code.
///
/// (`me` is the interpreter that runs the batch, dormant meanwhile.)
#[inline]
fn quiet_item(me: *const Interpreter, src: &Object) -> Option<Object> {
    if let Object::Iter(c) = src {
        // SAFETY: a step that runs no code.
        if let Some(v) = unsafe { c.peek_mut() }.and_then(crate::object::PyIterator::pure_next) {
            return Some(v);
        }
    }
    // SAFETY: as the JIT's helpers step a source: a shared view of the
    // interpreter for a step that runs no code.
    unsafe { (*me).quiet_step(src) }.flatten()
}

/// Let go of `v`, as the interpreter does.
#[inline]
fn release(me: *const Interpreter, v: Option<Object>) {
    if let Some(v) = v {
        // SAFETY: as [`quiet_item`]'s.
        unsafe { (*me).release(v) };
    }
}

/// The next items of the plain cursors `srcs`, all or none taken.
fn plain_row<const N: usize>(srcs: [&Object; N]) -> Option<[Object; N]> {
    let mut row = [const { Object::Unbound }; N];
    let mut from = [0; N];
    for k in 0..N {
        let taken = match srcs[k] {
            Object::Iter(c) => crate::seqiter::plain_cursor_take(c),
            _ => None,
        };
        let Some((v, at)) = taken else {
            // (The same cursor may be there twice.)
            for j in (0..k).rev() {
                if let Object::Iter(c) = srcs[j] {
                    c.borrow_mut().pure_rewind(from[j]);
                }
            }
            return None;
        };
        row[k] = v;
        from[k] = at;
    }
    Some(row)
}

/// Take the items of `l`'s next row, `l` a `zip`, into `row`, from plain
/// cursors, but for the last source's: whether all are there.
fn zip_row_fill(l: &crate::object::PyLazyIter, row: &mut Vec<Object>) -> bool {
    let crate::object::LazyIterKind::Zip { iters, held, .. } = &mut *l.state.borrow_mut() else {
        return false;
    };
    // (What an earlier step took first.)
    row.append(held);
    while row.len() + 1 < iters.len() {
        let Object::Iter(c) = &iters[row.len()] else {
            return false;
        };
        let Some((v, _)) = crate::seqiter::plain_cursor_take(c) else {
            return false;
        };
        row.push(v);
    }
    true
}

/// Leave in `l`, a `zip`, what a step of it took from its first sources: the
/// general step goes on from there.
fn zip_row_leave(l: &crate::object::PyLazyIter, row: Vec<Object>) {
    if row.is_empty() {
        return;
    }
    if let crate::object::LazyIterKind::Zip { held, .. } = &mut *l.state.borrow_mut() {
        *held = row;
    }
}

/// The adapter's own item for its source's, `v`, its state moved on: an
/// `enumerate`'s pair, a `zip`'s row (`pop` gives its other items, the last
/// one first), an `accumulate`'s total, or `v`.
fn made_by(
    l: &crate::object::PyLazyIter,
    pop: &mut dyn FnMut() -> Option<Object>,
    v: Object,
) -> Object {
    use crate::object::LazyIterKind;
    let (made, old) = match &mut *l.state.borrow_mut() {
        LazyIterKind::Enumerate { count, .. } => {
            let i = *count;
            *count = i.wrapping_add(1);
            (Object::new_tuple_array([Object::Int(i), v]), None)
        }
        LazyIterKind::Islice { next_idx, pos, .. } => {
            *pos += 1;
            *next_idx += 1;
            (v, None)
        }
        LazyIterKind::Zip { iters, .. } if iters.len() == 2 => {
            let x = pop().unwrap_or(Object::None);
            (Object::new_tuple_array([x, v]), None)
        }
        LazyIterKind::Zip { iters, .. } => {
            let mut row = vec![v];
            while row.len() < iters.len() {
                row.push(pop().unwrap_or(Object::None));
            }
            row.reverse();
            (Object::new_tuple(row), None)
        }
        LazyIterKind::Accumulate { total, .. } => {
            let old = total.replace(v.clone());
            (v, old)
        }
        _ => (v, None),
    };
    drop(old);
    made
}

/// The adapter under `l` whose items `l` makes its own of, if any: one that
/// calls Python, or one over such an adapter.
fn source_under(l: &crate::object::PyLazyIter) -> Option<Rc<crate::object::PyLazyIter>> {
    use crate::object::LazyIterKind;
    let of = |st: &LazyIterKind| match st {
        LazyIterKind::Enumerate { source, .. } | LazyIterKind::Islice { source, .. } => {
            match source {
                Object::LazyIter(l) => Some(l.clone()),
                _ => None,
            }
        }
        LazyIterKind::Zip { iters, .. } => match iters.last() {
            Some(Object::LazyIter(l)) => Some(l.clone()),
            _ => None,
        },
        _ => None,
    };
    // SAFETY: a read that runs no code; the view ends with the call.
    match unsafe { l.state.peek() } {
        Some(st) => of(st),
        None => of(&l.state.borrow()),
    }
}

/// The item of `l` for `v`, the result of the Python function that the
/// adapter under it (see [`calling_under`]) called.
pub(crate) fn made_over(
    l: &crate::object::PyLazyIter,
    pop: &mut dyn FnMut() -> Option<Object>,
    v: Object,
) -> Object {
    let v = match source_under(l) {
        Some(src) => made_over(&src, pop, v),
        None => v,
    };
    made_by(l, pop, v)
}

/// [`made_over`] of an `enumerate` or a `zip` of two, as the two items of
/// the pair.
pub(crate) fn made_pair(
    l: &crate::object::PyLazyIter,
    pop: &mut dyn FnMut() -> Option<Object>,
    v: Object,
) -> (Object, Object) {
    use crate::object::LazyIterKind;
    let v = match source_under(l) {
        Some(src) => made_over(&src, pop, v),
        None => v,
    };
    let first = match &mut *l.state.borrow_mut() {
        LazyIterKind::Enumerate { count, .. } => {
            let i = *count;
            *count = i.wrapping_add(1);
            Object::Int(i)
        }
        _ => pop().unwrap_or(Object::None),
    };
    (first, v)
}

/// The adapter that calls a Python function for the next item of `l`, `l`
/// itself or one under it, and how many items `zip`s on the way take first.
/// Its callback isn't looked at.
pub(crate) fn calling_under(
    l: &crate::object::PyLazyIter,
) -> Option<(&crate::object::PyLazyIter, usize)> {
    use crate::object::LazyIterKind;
    let (mut at, mut row) = (l, 0);
    for _ in 0..4 {
        // SAFETY: reads that run no code. The adapters' sources never
        // change but for a `chain`'s, and the caller's view ends before
        // anything runs.
        let src = match unsafe { at.state.peek() }? {
            LazyIterKind::Enumerate {
                source: Object::LazyIter(src),
                count,
                count_big: None,
            } if *count < i64::MAX => src,
            LazyIterKind::Islice {
                source: Object::LazyIter(src),
                next_idx,
                pos,
                stop,
                step: 1,
                done: false,
            } if pos == next_idx && stop.is_none_or(|s| *next_idx < s) => src,
            LazyIterKind::Zip {
                iters,
                strict: false,
                ..
            } => {
                let [first @ .., Object::LazyIter(src)] = iters.as_slice() else {
                    return None;
                };
                if !first.iter().all(|s| matches!(s, Object::Iter(_))) {
                    return None;
                }
                row += first.len();
                src
            }
            // (One whose iterable at hand is the calling adapter itself:
            // the callback may end it, or change it.)
            LazyIterKind::Chain {
                active: Some(Object::LazyIter(src)),
                ..
            } if row == 0 => {
                // SAFETY: as above.
                let calls = matches!(
                    unsafe { src.state.peek() }?,
                    LazyIterKind::Map { .. } | LazyIterKind::StarMap { .. }
                );
                return calls.then_some((src, 0));
            }
            LazyIterKind::Map { .. }
            | LazyIterKind::StarMap { .. }
            | LazyIterKind::Accumulate {
                func: Some(_),
                total: Some(_),
                initial: None,
                ..
            } => return (row <= 3).then_some((at, row)),
            _ => return None,
        };
        at = src;
    }
    None
}

/// The items that the `zip`s over `l`'s calling adapter take before it's
/// asked, in order, to `push`: `false` when one has none to give, or not by
/// a plain step, with what was taken left in the adapters for the general
/// step.
pub(crate) fn rows_under(l: &crate::object::PyLazyIter, push: &mut dyn FnMut(Object)) -> bool {
    use crate::object::LazyIterKind;
    // (All of the rows before any goes on the stack.)
    let mut rows: [Vec<Object>; 4] = Default::default();
    let mut zips: [Option<Rc<crate::object::PyLazyIter>>; 4] = Default::default();
    let mut n = 0;
    let mut at = None::<Rc<crate::object::PyLazyIter>>;
    loop {
        let here = at.as_deref().unwrap_or(l);
        // SAFETY: a read that runs no code, ending with the test.
        if matches!(unsafe { here.state.peek() }, Some(LazyIterKind::Zip { .. })) {
            let whole = zip_row_fill(here, &mut rows[n]);
            if !whole {
                zip_row_leave(here, std::mem::take(&mut rows[n]));
                for k in 0..n {
                    zip_row_leave(
                        zips[k].as_deref().unwrap_or(l),
                        std::mem::take(&mut rows[k]),
                    );
                }
                return false;
            }
            zips[n].clone_from(&at);
            n += 1;
        }
        let Some(src) = source_under(here) else {
            break;
        };
        at = Some(src);
    }
    for row in &mut rows[..n] {
        row.drain(..).for_each(&mut *push);
    }
    true
}

/// Give back what [`rows_under`] took, `pop` giving the last item first.
pub(crate) fn rows_back(l: &crate::object::PyLazyIter, pop: &mut dyn FnMut() -> Option<Object>) {
    use crate::object::LazyIterKind;
    if let Some(src) = source_under(l) {
        rows_back(&src, pop);
    }
    if let LazyIterKind::Zip { iters, held, .. } = &mut *l.state.borrow_mut() {
        let mut row = Vec::with_capacity(iters.len());
        while row.len() + 1 < iters.len() {
            row.extend(pop());
        }
        row.reverse();
        *held = row;
    }
}

/// The callback of the adapter under `l` raised `StopIteration`: whether a
/// `chain` on the way goes on with its next iterable.
pub(crate) fn chain_goes_on(l: &crate::object::PyLazyIter) -> bool {
    use crate::object::LazyIterKind;
    if let Some(src) = source_under(l) {
        return chain_goes_on(&src);
    }
    let ended = match &mut *l.state.borrow_mut() {
        LazyIterKind::Chain { active, .. } => active.take(),
        _ => return false,
    };
    drop(ended);
    true
}

/// The most calls of a batch: what a batch looks at once (a later compile
/// of the code, the tiers' counts) is looked at again after them.
const MOST: u32 = 64;

impl Interpreter {
    /// `f(*args)`, its result handed to `took`, and so on with the
    /// arguments that gives, for as long as nothing but plain returns
    /// happens and `took` takes them. `took` runs no Python code.
    ///
    /// `Ok(Some(v))`: the last call's result, not taken. `Ok(None)`: the
    /// last was taken. The outer `Err` gives back the arguments of a call
    /// not made, the first or a later one: no activation waits for `f`'s
    /// code (or it has other code by now), or the call isn't a plain one of
    /// exactly `N` arguments.
    pub(crate) fn kept_batch<const N: usize>(
        &mut self,
        f: &Rc<PyFunction>,
        args: [Object; N],
        took: &mut dyn FnMut(Object) -> Took<N>,
    ) -> Result<Result<Option<Object>, RuntimeError>, [Object; N]> {
        let Some(mut keep) = self.kept_take(f) else {
            return Err(args);
        };
        // (Each as `kept_call_with` and `kept_run` ask it.)
        let code = &keep.frame.code;
        let gen = crate::hot_gates::loop_gen();
        let depth_cell = crate::recursion::depth_cell();
        // SAFETY: the frame holds its code and with it its native code; the
        // thread's own cell.
        let (native, depth) = unsafe { ((*keep.native).latest(), (*depth_cell).get() + 1) };
        let ok = gen == keep.quiet_gen
            && code.arg_count as usize == N
            && code.kwonly_count == 0
            && !code.has_varargs
            && !code.has_varkeywords
            && self.inline_calls_ok()
            && !(crate::recursion::probes_at(depth)
                && stacker::remaining_stack().is_none_or(|r| r < 512 * 1024))
            && native.enters_at(0)
            && !self.recs.full();
        let cells = if keep.closed && f.closure.is_empty() {
            Some(Cells::none())
        } else {
            f.lean_cells_ref(code)
        };
        let (true, Some(cells)) = (ok, cells) else {
            self.lean_keep_store(keep);
            return Err(args);
        };
        let crate::recursion::Enter::Ok(_guard) = crate::recursion::enter_with(depth_cell) else {
            self.lean_keep_store(keep);
            return Err(args);
        };
        // SAFETY: as in `kept_call_with`: the caller holds `f` across the
        // calls, whose handles the frame borrows for them.
        unsafe {
            let frame: &mut Frame = &mut keep.frame;
            std::ptr::write(&raw mut frame.globals, borrowed_rc(&f.globals));
            std::ptr::write(&raw mut frame.builtins, borrowed_rc(&f.builtins));
            std::ptr::write(&raw mut frame.cells, cells.borrowed());
            if frame.stack.capacity() < native.need() {
                frame.stack.reserve(native.need());
            }
        }
        // SAFETY: the kept activation is this call's own until it is put
        // back, and `native` its code's.
        unsafe { self.kept_batch_run(keep, f, native, gen, depth_cell, args, took) }
    }

    /// [`Self::kept_batch`]'s calls, over the activation `keep` bound to
    /// their function.
    ///
    /// # Safety
    ///
    /// `native` is the compiled body of `keep`'s code, entered at its
    /// start, and `snap_gen` a quiet loop's generation.
    unsafe fn kept_batch_run<const N: usize>(
        &mut self,
        mut keep: Box<KeptRun>,
        f: &Rc<PyFunction>,
        native: *const frame_jit::Native,
        snap_gen: u64,
        depth_cell: *const std::cell::Cell<usize>,
        args: [Object; N],
        took: &mut dyn FnMut(Object) -> Took<N>,
    ) -> Result<Result<Option<Object>, RuntimeError>, [Object; N]> {
        let exc_depth_on_entry = self.exc_info_len();
        let maybe_dead = gc_trace::maybe_dead_flag();
        let frame: *mut Frame = &raw mut *keep.frame.0;
        keep.act.frame = frame;
        let mut left = keep.uses.min(MOST);
        let mut back = None;
        // SAFETY: the box's own fields, which nothing else reaches while a
        // body runs but through these handles.
        let result = unsafe {
            let code: &Rc<_> = &(*frame).code;
            let hint = &code.jit_hint;
            let base = (*frame).locals.as_mut_ptr();
            for (k, a) in args.into_iter().enumerate() {
                base.add(k).write(a);
            }
            let act: *mut LeanAct = &raw mut keep.act;
            let mut shell: QuietShell<'static> = QuietShell::Lazy(&mut *act);
            let (last, shell): (*mut usize, *mut QuietShell<'static>) =
                (&raw mut keep.last, &raw mut shell);
            let mut sw = CoreSwitch {
                cur: frame,
                last,
                inl: &raw mut keep.inl,
                root: frame,
                root_shell: shell,
                root_last: last,
                entry_depth: 0,
                entry_frame: frame,
                entry_shell: shell,
                entry_last: last,
                entry_dead: false,
                pending: None,
                scratch: usize::MAX,
                maybe_dead,
                depth_cell,
                obs_gen: crate::trace::observer_gen(),
                calls_ok: true,
                snap_gen,
            };
            self.sync_recs(&sw);
            loop {
                left -= 1;
                keep.uses -= 1;
                keep.last = usize::MAX;
                hint.bump_lean_entries();
                // (As a fresh frame starts.)
                (*frame).pc = 0;
                (*frame).agen_yielded_value = true;
                (*frame).suppress_call_event = false;
                (*frame).gen_first_resume = false;
                (*frame).sent_consumed = false;
                let mut st = self.kept_state(frame, &raw mut sw, snap_gen, maybe_dead, depth_cell);
                let status = (*native).run_direct(&mut st, 0);
                if status != frame_jit::DIRECT_RET
                    || st.len != 1
                    || sw.pending.is_some()
                    || keep.act.shell.is_some()
                    || crate::hot_gates::loop_gen() != snap_gen
                {
                    let r = self.kept_rest(
                        &raw mut *keep,
                        &mut sw,
                        &mut st,
                        status,
                        snap_gen,
                        exc_depth_on_entry,
                    );
                    break r.map(Some);
                }
                // A return nothing looked at: the value, off the stack.
                debug_assert!(keep.inl.is_empty() && st.err.is_none());
                if self.gil_countdown > 1 {
                    self.gil_countdown -= 1;
                }
                (*frame).stack.set_len(0);
                let v = st.stack.read();
                if !(*frame).left_plain() {
                    break Ok(Some(v));
                }
                (*frame).unbind_kept_locals();
                if left == 0 || crate::tier2::builtin_call_warms(hint.lean_entries() + 1) {
                    break Ok(Some(v));
                }
                match took(v) {
                    Took::Next(args) => {
                        // (The call, or what was released since, may have
                        // given the function other code, or a tracer come.)
                        if crate::hot_gates::loop_gen() != snap_gen
                            || !std::ptr::eq(Rc::as_ptr(&*f.code.as_ptr()), Rc::as_ptr(code))
                        {
                            back = Some(args);
                            break Ok(None);
                        }
                        for (k, a) in args.into_iter().enumerate() {
                            base.add(k).write(a);
                        }
                    }
                    Took::Last => break Ok(None),
                    Took::Left(v) => break Ok(Some(v)),
                }
            }
        };
        self.kept_done(keep, result.is_ok());
        match back {
            Some(args) => Err(args),
            None => Ok(result),
        }
    }

    /// `func(v)` for each `v` that `next` gives, where `func` is a Python
    /// function, or a method bound to one, with a kept activation waiting:
    /// its results handed to `take`, which gives back one it leaves. `next`
    /// and `take` run no Python code.
    ///
    /// `Some(Ok(None))`: `next` gave none. `Some(Ok(Some(r)))`: `r` was left.
    /// `None`: for the general way, with nothing of `next`'s lost.
    pub(crate) fn kept_calls(
        &mut self,
        func: &Object,
        globals: &Rc<RefCell<DictData>>,
        next: &mut dyn FnMut() -> Option<Object>,
        take: &mut dyn FnMut(Object) -> Option<Object>,
    ) -> Option<Result<Option<Object>, RuntimeError>> {
        match func {
            Object::Function(f) => self.kept_calls_of(f, globals, || next().map(|v| [v]), take),
            Object::BoundMethod(bm) if !bm.redispatch_descriptor => match &bm.function {
                Object::Function(f) => {
                    let recv = &bm.receiver;
                    self.kept_calls_of(f, globals, || next().map(|v| [recv.clone(), v]), take)
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// [`Self::kept_calls`] of a function with all its arguments.
    fn kept_calls_of<const N: usize>(
        &mut self,
        f: &Rc<PyFunction>,
        globals: &Rc<RefCell<DictData>>,
        mut next: impl FnMut() -> Option<[Object; N]>,
        take: &mut dyn FnMut(Object) -> Option<Object>,
    ) -> Option<Result<Option<Object>, RuntimeError>> {
        // (A call of a shape that no batch runs declines each time.)
        let mut tries = 2;
        loop {
            if !self.lean_kept(f) {
                return None;
            }
            let Some(args) = next() else {
                return Some(Ok(None));
            };
            let ran = if tries == 0 {
                Err(args)
            } else {
                // (One that `take` left is the caller's, not to be offered
                // again.)
                let mut left = false;
                let mut took = |r| match take(r) {
                    None => next().map_or(Took::Last, Took::Next),
                    Some(r) => {
                        left = true;
                        Took::Left(r)
                    }
                };
                let ran = self.kept_batch(f, args, &mut took);
                if left {
                    return ran.ok();
                }
                ran
            };
            let r = match ran {
                Ok(Ok(None)) => return Some(Ok(None)),
                Ok(Ok(Some(r))) => Ok(r),
                Ok(Err(e)) => Err(e),
                Err(args) => {
                    tries = tries.max(1) - 1;
                    let ran = match self.kept_take(f) {
                        Some(keep) => self.kept_call(keep, f, args),
                        None => Err(args),
                    };
                    ran.unwrap_or_else(|args| {
                        self.callback_call(&Object::Function(f.clone()), Vec::from(args), globals)
                    })
                }
            };
            match r.map(&mut *take) {
                Ok(None) => {}
                Ok(left) => return Some(Ok(left)),
                Err(e) => return Some(Err(e)),
            }
        }
    }

    /// The items of `l`, an adapter with a kept activation waiting for its
    /// callback, onto `out`: whether all of them are there (`false`, nothing
    /// taken, for any other adapter).
    pub(crate) fn kept_collect(
        &mut self,
        l: &Rc<crate::object::PyLazyIter>,
        out: &mut Vec<Object>,
        globals: &Rc<RefCell<DictData>>,
    ) -> Result<bool, RuntimeError> {
        let before = out.len();
        loop {
            let step = self.kept_adapter_run(l, globals, &mut |x| {
                out.push(x);
                None
            });
            match step {
                Some(Ok(Some(x))) => out.push(x),
                Some(Ok(None)) => return Ok(true),
                Some(Err(e)) if crate::seqiter::is_stop_iteration(&e) => return Ok(true),
                Some(Err(e)) => return Err(e),
                None if out.len() == before => return Ok(false),
                // (A step that runs in no row, and on from there.)
                None => match self.lazy_iter_next(l, globals)? {
                    Some(x) => out.push(x),
                    None => return Ok(true),
                },
            }
        }
    }

    /// The pairs of `first`'s plain steps and the items of `calls`, an
    /// adapter with a kept activation waiting for its callback, onto `out`
    /// in the order `zip` steps the two: whether either ended it, or `false`
    /// at a step for the general way. `None`, nothing taken, for any other
    /// adapter.
    pub(crate) fn kept_pairs(
        &mut self,
        first: &Rc<RefCell<crate::object::PyIterator>>,
        calls: &Rc<crate::object::PyLazyIter>,
        globals: &Rc<RefCell<DictData>>,
        out: &mut Vec<(Object, Object)>,
    ) -> Option<Result<bool, RuntimeError>> {
        if !self.kept_adapter(calls) {
            return None;
        }
        let (x, _) = crate::seqiter::plain_cursor_take(first)?;
        let mut waiting = Some(x);
        let ran = self.kept_adapter_run(calls, globals, &mut |y| {
            let Some(x) = waiting.take() else {
                return Some(y);
            };
            out.push((x, y));
            match crate::seqiter::plain_cursor_take(first) {
                Some((x, _)) => {
                    waiting = Some(x);
                    None
                }
                // (Its end, or a step that isn't plain: no item.)
                None => Some(Object::Unbound),
            }
        });
        let y = match ran {
            Some(Ok(Some(Object::Unbound))) => return Some(Ok(false)),
            Some(r) => r,
            None => self.seq_step_source(&Object::LazyIter(calls.clone()), globals),
        };
        match y {
            Ok(Some(y)) => {
                if let Some(x) = waiting.take() {
                    out.push((x, y));
                }
                Some(Ok(false))
            }
            r => {
                // (The first source's item is lost, as CPython loses it.)
                if let Some(x) = waiting.take() {
                    self.release(x);
                }
                Some(r.map(|_| true))
            }
        }
    }

    /// Whether `l` calls a Python function with a kept activation waiting
    /// for each item, or hands on the items of an adapter that does.
    fn kept_adapter(&self, l: &crate::object::PyLazyIter) -> bool {
        use crate::object::LazyIterKind;
        // SAFETY: a read that runs no code; the view ends with this call.
        let Some(st) = (unsafe { l.state.peek() }) else {
            return false;
        };
        match st {
            LazyIterKind::Map { func, .. }
            | LazyIterKind::Filter { func, .. }
            | LazyIterKind::FilterFalse { func, .. }
            | LazyIterKind::StarMap { func, .. }
            | LazyIterKind::DropWhile { func, .. }
            | LazyIterKind::TakeWhile { func, .. }
            | LazyIterKind::Accumulate {
                func: Some(func), ..
            } => match func {
                Object::Function(f) => self.lean_kept(f),
                Object::BoundMethod(bm) => {
                    matches!(&bm.function, Object::Function(f) if self.lean_kept(f))
                }
                _ => false,
            },
            LazyIterKind::Enumerate { source, .. }
            | LazyIterKind::Islice { source, .. }
            | LazyIterKind::Chain {
                active: Some(source),
                ..
            } => matches!(source, Object::LazyIter(l) if self.kept_adapter(l)),
            LazyIterKind::Zip {
                iters,
                strict: false,
                ..
            } => matches!(
                iters.as_slice(),
                [.., Object::Iter(_), Object::LazyIter(l)] if self.kept_adapter(l)
            ),
            LazyIterKind::Grouper { parent, .. } => crate::seqiter::group_source(parent)
                .is_some_and(|(func, _)| matches!(&func, Object::Function(f) if self.lean_kept(f))),
            _ => false,
        }
    }

    /// The step of an adapter whose callback has a kept activation waiting
    /// (see `Interpreter::kept_adapter_step`), or of one over such an
    /// adapter, and the steps after it for as long as `take` takes their
    /// items (it gives back one it leaves, which this returns as a step's).
    /// `None` leaves the next step to the general way.
    pub(crate) fn kept_adapter_run(
        &mut self,
        l: &Rc<crate::object::PyLazyIter>,
        globals: &Rc<RefCell<DictData>>,
        take: &mut dyn FnMut(Object) -> Option<Object>,
    ) -> Option<Result<Option<Object>, RuntimeError>> {
        use crate::object::LazyIterKind;
        if !self.kept_adapter(l) {
            return None;
        }
        // What runs, each handle copied: the callback may step the adapter.
        enum Shape {
            Map(Object, Object),
            MapOf(Rc<PyFunction>, Vec<Object>),
            Ask(Object, Object, Test),
            Star(Rc<PyFunction>, Object),
            Sum(Rc<PyFunction>, Object),
            Over(Rc<crate::object::PyLazyIter>, Hand),
            Group(Rc<crate::object::PyLazyIter>, Object),
        }
        // SAFETY: reads that run no code; the view ends with the match.
        let shape = match unsafe { l.state.peek()? } {
            LazyIterKind::Map {
                func,
                iters,
                strict,
            } => match (iters.as_slice(), func) {
                ([src], _) => Shape::Map(func.clone(), src.clone()),
                ([_, _] | [_, _, _], Object::Function(f)) if !strict => {
                    Shape::MapOf(f.clone(), iters.clone())
                }
                _ => return None,
            },
            LazyIterKind::Filter { func, source } => {
                Shape::Ask(func.clone(), source.clone(), Test::Keep(true))
            }
            LazyIterKind::FilterFalse { func, source } => {
                Shape::Ask(func.clone(), source.clone(), Test::Keep(false))
            }
            LazyIterKind::TakeWhile {
                func,
                source,
                stopped: false,
            } => Shape::Ask(func.clone(), source.clone(), Test::While),
            LazyIterKind::DropWhile {
                func,
                source,
                started,
            } => {
                let test = if *started { Test::Past } else { Test::Until };
                Shape::Ask(func.clone(), source.clone(), test)
            }
            LazyIterKind::StarMap {
                func: Object::Function(f),
                source,
            } => Shape::Star(f.clone(), source.clone()),
            LazyIterKind::Accumulate {
                source,
                func: Some(Object::Function(f)),
                total,
                initial: None,
            } => {
                // (The first item is the first sum.)
                if total.is_none() {
                    return Some(self.lazy_iter_next(l, globals));
                }
                Shape::Sum(f.clone(), source.clone())
            }
            LazyIterKind::Enumerate {
                source: Object::LazyIter(inner),
                count,
                count_big: None,
            } if *count < i64::MAX / 2 => Shape::Over(inner.clone(), Hand::Count),
            LazyIterKind::Islice {
                source: Object::LazyIter(inner),
                next_idx,
                pos,
                stop,
                step,
                done: false,
            } if stop.is_none_or(|s| *next_idx < s) => {
                // (A step that skips items.)
                if pos != next_idx || *step != 1 {
                    return Some(self.lazy_iter_next(l, globals));
                }
                Shape::Over(inner.clone(), Hand::Slice)
            }
            LazyIterKind::Chain {
                active: Some(Object::LazyIter(inner)),
                ..
            } => Shape::Over(inner.clone(), Hand::On),
            LazyIterKind::Zip { iters, .. } => {
                let [.., Object::LazyIter(inner)] = iters.as_slice() else {
                    return None;
                };
                Shape::Over(inner.clone(), Hand::Pair)
            }
            LazyIterKind::Grouper { parent, tgtkey } => {
                // (The group's first value waits, or it's another group's
                // turn.)
                if !crate::seqiter::group_asks(parent, l) {
                    return Some(self.lazy_iter_next(l, globals));
                }
                Shape::Group(parent.clone(), tgtkey.clone())
            }
            _ => return None,
        };
        let me: *const Self = self;
        match shape {
            // (A callback for each result of another's: turn about, each in
            // its own activation.)
            Shape::Map(func, Object::LazyIter(inner)) if self.kept_adapter(&inner) => loop {
                let v = match self.kept_adapter_run(&inner, globals, &mut Some)? {
                    Ok(Some(v)) => v,
                    end => return Some(end),
                };
                let r = match self.kept_callback1(&func, v) {
                    Ok(r) => r,
                    Err(v) => self.seq_call1(&func, v, globals),
                };
                match r.map(&mut *take) {
                    Ok(None) => {}
                    Ok(left) => return Some(Ok(left)),
                    Err(e) => return Some(Err(e)),
                }
            },
            Shape::Map(func, src) => {
                let mut next = || quiet_item(me, &src);
                match self.kept_calls(&func, globals, &mut next, take)? {
                    // (The end, which the single step tells.)
                    Ok(None) => self.kept_adapter_step(l, globals),
                    r => Some(r),
                }
            }
            Shape::MapOf(f, iters) => {
                let r = match iters.as_slice() {
                    [a, b] => self.kept_calls_of(&f, globals, || plain_row([a, b]), take)?,
                    [a, b, c] => self.kept_calls_of(&f, globals, || plain_row([a, b, c]), take)?,
                    _ => return None,
                };
                match r {
                    Ok(None) => None,
                    r => Some(r),
                }
            }
            Shape::Ask(func, src, test) => self.kept_ask(l, globals, &func, &src, test, take),
            Shape::Star(f, src) => self.kept_star(globals, &f, &src, take),
            Shape::Sum(f, src) => {
                let mut next = || {
                    let v = quiet_item(me, &src)?;
                    let total = match &*l.state.borrow() {
                        LazyIterKind::Accumulate { total: Some(t), .. } => t.clone(),
                        _ => unreachable!("a sum was taken"),
                    };
                    Some([total, v])
                };
                let mut take = |r: Object| {
                    let old = match &mut *l.state.borrow_mut() {
                        LazyIterKind::Accumulate { total, .. } => total.replace(r.clone()),
                        _ => None,
                    };
                    release(me, old);
                    take(r)
                };
                match self.kept_calls_of(&f, globals, &mut next, &mut take)? {
                    Ok(None) => None,
                    r => Some(r),
                }
            }
            Shape::Over(inner, hand) => self.kept_over(l, globals, &inner, hand, take),
            Shape::Group(parent, key) => self.kept_group(l, globals, &parent, &key, take),
        }
    }

    /// [`Self::kept_adapter_run`] of `l`, the group of the `groupby` `parent`
    /// whose key is `group`, with no value of it waiting: the key function
    /// asked of each value.
    fn kept_group(
        &mut self,
        l: &Rc<crate::object::PyLazyIter>,
        globals: &Rc<RefCell<DictData>>,
        parent: &Rc<crate::object::PyLazyIter>,
        group: &Object,
        take: &mut dyn FnMut(Object) -> Option<Object>,
    ) -> Option<Result<Option<Object>, RuntimeError>> {
        use crate::seqiter;
        let (func, src) = seqiter::group_source(parent)?;
        let me: *const Self = self;
        // (The value last asked about, and whether it was left.)
        let value = std::cell::Cell::new(None);
        let left = std::cell::Cell::new(false);
        let asked = {
            let mut next = || {
                if !seqiter::group_asks(parent, l) {
                    return None;
                }
                let v = quiet_item(me, &src)?;
                value.set(Some(v.clone()));
                Some(v)
            };
            let mut take = |key: Object| {
                if !seqiter::in_group(parent, group, &key) {
                    return Some(key);
                }
                release(me, Some(key));
                let back = take(value.take()?)?;
                value.set(Some(back));
                left.set(true);
                Some(Object::None)
            };
            self.kept_calls(&func, globals, &mut next, &mut take)?
        };
        match asked {
            // (The source's end, which the general step tells.)
            Ok(None) => None,
            Ok(Some(_)) if left.get() => Some(Ok(value.take())),
            // (The next group's first value, say: the general step compares
            // the keys.)
            Ok(Some(key)) => {
                if let Some(v) = value.take() {
                    seqiter::group_told(l, key, v);
                }
                None
            }
            Err(e) => {
                release(me, value.take());
                Some(Err(e))
            }
        }
    }

    /// [`Self::kept_adapter_run`] of an adapter that asks `func` of each
    /// item of `src` (a `filter`, say).
    fn kept_ask(
        &mut self,
        l: &Rc<crate::object::PyLazyIter>,
        globals: &Rc<RefCell<DictData>>,
        func: &Object,
        src: &Object,
        test: Test,
        take: &mut dyn FnMut(Object) -> Option<Object>,
    ) -> Option<Result<Option<Object>, RuntimeError>> {
        use crate::object::LazyIterKind;
        let me: *const Self = self;
        if matches!(test, Test::Past) {
            while let Some(v) = quiet_item(me, src) {
                if let Some(left) = take(v) {
                    return Some(Ok(Some(left)));
                }
            }
            return None;
        }
        // Whether the item that `func` answered `b` for is the adapter's
        // (`None` stops the asking).
        let passes = |b: bool| match test {
            Test::Keep(want) => Some(b == want),
            Test::While => b.then_some(true),
            Test::Until | Test::Past => b.then_some(false),
        };
        loop {
            // (The item last asked about, and whether it was left.)
            let item = std::cell::Cell::new(None);
            let left = std::cell::Cell::new(false);
            let asked = {
                let mut next = || {
                    let v = quiet_item(me, src)?;
                    item.set(Some(v.clone()));
                    Some(v)
                };
                let mut take = |r: Object| {
                    let Object::Bool(b) = r else {
                        return Some(r);
                    };
                    match passes(b) {
                        Some(true) => {
                            let back = take(item.take()?)?;
                            item.set(Some(back));
                            left.set(true);
                            Some(r)
                        }
                        Some(false) => {
                            release(me, item.take());
                            None
                        }
                        None => Some(r),
                    }
                };
                self.kept_calls(func, globals, &mut next, &mut take)?
            };
            let answer = match asked {
                // (The end, which the single step tells.)
                Ok(None) => return self.kept_adapter_step(l, globals),
                Ok(Some(_)) if left.get() => return Some(Ok(item.take())),
                Ok(Some(Object::Bool(b))) => Ok(b),
                Ok(Some(r)) => {
                    let t = self.obj_truthy(&r, globals);
                    self.release(r);
                    t
                }
                Err(e) => Err(e),
            };
            let v = item.take()?;
            let b = match answer {
                Ok(b) => b,
                Err(e) => {
                    self.release(v);
                    return Some(Err(e));
                }
            };
            match passes(b) {
                Some(true) => return Some(Ok(Some(v))),
                Some(false) => self.release(v),
                None => {
                    match &mut *l.state.borrow_mut() {
                        LazyIterKind::TakeWhile { stopped, .. } => *stopped = true,
                        LazyIterKind::DropWhile { started, .. } => {
                            *started = true;
                            return Some(Ok(Some(v)));
                        }
                        _ => {}
                    }
                    self.release(v);
                    return Some(Ok(None));
                }
            }
        }
    }

    /// [`Self::kept_adapter_run`] of `starmap(f, src)`.
    fn kept_star(
        &mut self,
        globals: &Rc<RefCell<DictData>>,
        f: &Rc<PyFunction>,
        src: &Object,
        take: &mut dyn FnMut(Object) -> Option<Object>,
    ) -> Option<Result<Option<Object>, RuntimeError>> {
        /// The arguments of a row, or a row of another kind into `odd`.
        fn args<const N: usize>(
            me: *const Interpreter,
            row: Object,
            odd: &std::cell::Cell<Option<Object>>,
        ) -> Option<[Object; N]> {
            let args = match &row {
                Object::Tuple(t) if t.len() == N => Some(std::array::from_fn(|k| t[k].clone())),
                _ => None,
            };
            if args.is_some() {
                release(me, Some(row));
            } else {
                odd.set(Some(row));
            }
            args
        }
        let me: *const Self = self;
        let first = quiet_item(me, src)?;
        let width = match &first {
            Object::Tuple(t) => t.len(),
            _ => 0,
        };
        let odd = std::cell::Cell::new(None);
        let mut row = Some(first);
        let mut rows = || row.take().or_else(|| quiet_item(me, src));
        let ran = match width {
            1 => self.kept_calls_of(f, globals, || args::<1>(me, rows()?, &odd), take),
            2 => self.kept_calls_of(f, globals, || args::<2>(me, rows()?, &odd), take),
            3 => self.kept_calls_of(f, globals, || args::<3>(me, rows()?, &odd), take),
            _ => Some(Ok(None)),
        };
        match ran {
            Some(Ok(None)) | None => {}
            r => return r,
        }
        // (A row taken that no batch took: its call the general way.)
        let row = odd.take().or(row)?;
        let args = match &row {
            Object::Tuple(items) => crate::object::cloned_vec(items),
            other => match self.collect_iterable(other, globals) {
                Ok(args) => args,
                Err(e) => return Some(Err(e)),
            },
        };
        self.release(row);
        let func = Object::Function(f.clone());
        Some(self.callback_call(&func, args, globals).map(Some))
    }

    /// [`Self::kept_adapter_run`] of `l`, an adapter that makes its items of
    /// those of `inner`, which calls a Python function for each.
    fn kept_over(
        &mut self,
        l: &Rc<crate::object::PyLazyIter>,
        globals: &Rc<RefCell<DictData>>,
        inner: &Rc<crate::object::PyLazyIter>,
        hand: Hand,
        take: &mut dyn FnMut(Object) -> Option<Object>,
    ) -> Option<Result<Option<Object>, RuntimeError>> {
        use crate::object::LazyIterKind;
        // (A `zip`'s earlier sources are asked first; what they gave waits
        // here, and goes back to the adapter if no row comes of it.)
        let pairs = matches!(hand, Hand::Pair);
        let row = RefCell::new(Vec::new());
        if pairs && !zip_row_fill(l, &mut row.borrow_mut()) {
            zip_row_leave(l, row.take());
            return None;
        }
        // The adapter's item for `inner`'s next, and whether another may
        // follow.
        let make = |v: Object| -> (Object, bool) {
            let v = made_by(l, &mut || row.borrow_mut().pop(), v);
            let more = match (&*l.state.borrow(), hand) {
                (LazyIterKind::Islice { next_idx, stop, .. }, Hand::Slice) => {
                    stop.is_none_or(|s| *next_idx < s)
                }
                _ => true,
            };
            (v, more)
        };
        // (Whether the item that came back is the adapter's already.)
        let made = std::cell::Cell::new(false);
        let mut take = |v: Object| {
            let (v, more) = make(v);
            let back = if more { take(v) } else { Some(v) };
            if back.is_some() {
                made.set(true);
                return back;
            }
            if pairs && !zip_row_fill(l, &mut row.borrow_mut()) {
                // (An earlier source that has none, or whose step isn't a
                // plain one: no item, and the general step from here.)
                made.set(true);
                return Some(Object::Unbound);
            }
            None
        };
        let ran = self.kept_adapter_run(inner, globals, &mut take);
        let lost = match ran {
            None | Some(Ok(Some(Object::Unbound))) => {
                zip_row_leave(l, row.take());
                return None;
            }
            Some(Ok(Some(v))) if made.get() => return Some(Ok(Some(v))),
            Some(Ok(Some(v))) => return Some(Ok(Some(make(v).0))),
            Some(Err(e)) if !crate::seqiter::is_stop_iteration(&e) => Some(e),
            Some(Ok(None) | Err(_)) => None,
        };
        // (The row is lost, as CPython loses it.)
        for x in row.take() {
            self.release(x);
        }
        if let Some(e) = lost {
            return Some(Err(e));
        }
        // The end of `inner`: a `chain`'s next iterable, or the adapter's
        // end.
        if matches!(hand, Hand::On) {
            let ended = match &mut *l.state.borrow_mut() {
                LazyIterKind::Chain { active, .. } => active.take(),
                _ => None,
            };
            drop(ended);
            return Some(self.lazy_iter_next(l, globals));
        }
        Some(Ok(None))
    }

    /// [`Self::lazy_iter_next`], going on for as long as `take` takes the
    /// items where the adapter's callback can be called in a row.
    pub(crate) fn lazy_iter_next_into(
        &mut self,
        l: &Rc<crate::object::PyLazyIter>,
        globals: &Rc<RefCell<DictData>>,
        take: &mut dyn FnMut(Object) -> Option<Object>,
    ) -> Result<Option<Object>, RuntimeError> {
        match self.kept_adapter_run(l, globals, take) {
            Some(Err(e)) if crate::seqiter::is_stop_iteration(&e) => Ok(None),
            Some(r) => r,
            None => self.lazy_iter_next(l, globals),
        }
    }
}
