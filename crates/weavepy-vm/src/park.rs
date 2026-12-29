//! Making and freeing instances of plain classes quickly.
//!
//! Most classes' `__init__` only stores its arguments, and most instances
//! live briefly. Two things a class keeps make such a construction a few
//! checks and one store per field:
//!
//! - [`QuickInit`], where each argument of a call goes (and what the other
//!   fields hold), proved by an earlier construction of the same class
//!   version;
//! - a [`Rack`] of its own dead instances, their values gone but their
//!   storage still laid out, for the next ones to take over.
//!
//! A parked instance holds no counted reference to its class (the class
//! would never die), and is freed with it.
//!
//! The instances of an extension's type have a C struct each, whose making
//! costs more than the instance's. A class keeps some of its dead ones too,
//! each with its struct ([`park_pair`]), for the C-API layer to renew.
//!
//! Everything here runs under the GIL with the reference-count bias held
//! (see [`crate::rc`]): when it isn't, nothing parks and nothing is taken.

use crate::object::{Object, PyFunction};
use crate::sync::Rc;
use crate::types::{InstancePlan, PyInstance, TypeObject};
use std::cell::UnsafeCell;
use std::mem::MaybeUninit;

/// How many dead instances a class keeps.
const ROOM: usize = 64;

/// The most fields a [`QuickInit`] fills.
pub(crate) const FIELDS: usize = 8;

/// Marks a shape as a slot layout's (see [`Rack::shape`]).
const SLOTS: usize = 1;

/// A class's parked instances.
#[derive(Default)]
struct Rack {
    /// What the values of every parked instance are laid out over: the
    /// address of the class's shared names, or its slot layout's word with
    /// [`SLOTS`] set. `0` for a class that parks nothing.
    shape: usize,
    /// The room for values each has at least (split values only).
    cap: u32,
    len: u32,
    items: Option<Box<[MaybeUninit<*const PyInstance>; ROOM]>>,
}

/// How a call of a class with one number of arguments fills the new
/// instance.
#[derive(Default)]
struct QuickInit {
    /// The class version this was proved for (`0`, nothing is).
    ver: u64,
    /// The loop generation the interpreter was last found quiet at (see
    /// `Interpreter::lean_snapshot`).
    gen: u64,
    /// As the class's [`Rack::shape`].
    shape: usize,
    argc: u32,
    /// How many of the values `dest` and `rest` fill (all of a split
    /// instance's).
    fields: u32,
    /// The field each argument goes to.
    dest: [u8; FIELDS],
    /// Whether `rest` holds defaults of the function's, which a
    /// `__defaults__` assignment replaces.
    defaults: bool,
    /// The fields no argument fills, and what goes there: values atomic to
    /// the collector, which sees none of this.
    rest: Vec<(u8, Object)>,
    /// The fields that take an empty container of their own: a dictionary,
    /// or a list.
    fresh: Vec<(u8, bool)>,
}

/// What a [`QuickInit`] is made of (see [`ClassPark::learn`]).
pub(crate) struct QuickFields {
    /// The field each argument goes to.
    pub(crate) dest: Vec<u8>,
    pub(crate) rest: Vec<(u8, Object)>,
    pub(crate) fresh: Vec<(u8, bool)>,
    /// How many fields all of these cover.
    pub(crate) fields: usize,
    /// The fewest fields to make room for (split values only).
    pub(crate) room: usize,
}

/// A class's [`Rack`], and a [`QuickInit`] for calls with an even and an
/// odd number of arguments (a constructor with one optional argument is
/// called both ways).
#[derive(Default)]
pub(crate) struct ClassPark {
    rack: UnsafeCell<Rack>,
    quick: [UnsafeCell<QuickInit>; 2],
    /// The class version and number of arguments a call was last found to
    /// have no [`QuickInit`] for.
    refused: std::cell::Cell<(u64, usize)>,
    /// An extension type's dead instances, each with its struct.
    pairs: UnsafeCell<Vec<*const PyInstance>>,
}

// SAFETY: touched only with the GIL held (see the module docs); a class
// that is being dropped is unshared.
unsafe impl Send for ClassPark {}
// SAFETY: as above.
unsafe impl Sync for ClassPark {}

impl std::fmt::Debug for ClassPark {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClassPark")
    }
}

impl Drop for ClassPark {
    fn drop(&mut self) {
        self.rack.get_mut().empty();
        for inst in std::mem::take(self.pairs.get_mut()) {
            // SAFETY: as in `Rack::empty`; the struct's own deallocation
            // has run.
            unsafe {
                (*inst)
                    .class
                    .as_ptr()
                    .write(crate::builtin_types::builtin_types().object_.clone());
                let body = (*inst).c_body.get();
                (*inst).c_body.set(0);
                if let Some(free) = PAIR_FREE.get() {
                    free(body);
                }
                crate::rc::drop_arc(std::sync::Arc::from_raw(inst));
            }
        }
    }
}

impl Rack {
    /// Keep instances laid out over `shape` with room for `cap` values from
    /// here on.
    fn suit(&mut self, shape: usize, cap: u32) {
        if self.shape != shape || self.cap < cap {
            self.empty();
            self.shape = shape;
            self.cap = cap;
        }
    }

    /// Free the parked instances.
    #[cold]
    #[inline(never)]
    fn empty(&mut self) {
        let n = std::mem::take(&mut self.len) as usize;
        let Some(items) = self.items.take() else {
            return;
        };
        for p in &items[..n] {
            // SAFETY: each parked instance is owned here alone. It names
            // its class without a counted reference, so another class (any
            // that lives) takes that one's place unreleased; its values
            // are gone, so freeing it runs no code.
            unsafe {
                let inst = p.assume_init();
                (*inst)
                    .class
                    .as_ptr()
                    .write(crate::builtin_types::builtin_types().object_.clone());
                crate::rc::drop_arc(std::sync::Arc::from_raw(inst));
            }
        }
    }
}

/// Whether instances may park and be taken now: this thread alone updates
/// reference counts, and nothing watches releases.
#[inline(always)]
fn open() -> bool {
    crate::rc::refcounts_biased() && crate::sync::release_gates() == 0
}

/// The instance at `inst`, whose last reference the caller is giving up,
/// parked for its class's next one: `true` took that reference over. On
/// `false` the caller frees the instance as it would have (its values may
/// be gone already).
///
/// # Safety
///
/// `inst` came from an `Rc`'s allocation; the caller owns its one strong
/// reference and, on `true`, never uses it again.
#[inline]
pub(crate) unsafe fn park(inst: *const PyInstance) -> bool {
    if cfg!(weavepy_memcheck) {
        return false;
    }
    if !open() {
        return false;
    }
    // SAFETY: the caller's contract; the class outlives the call (the
    // instance holds it until the end, where others must).
    unsafe {
        let i = &*inst;
        let ty = Rc::as_ptr(&*i.class.as_ptr());
        let rack = (*ty).park.rack.get();
        let shape = (*rack).shape;
        if shape == 0 || (*rack).len as usize >= ROOM {
            return false;
        }
        let class_owners = crate::rc::strong_word(ty);
        let relaxed = std::sync::atomic::Ordering::Relaxed;
        if (*class_owners).load(relaxed) < 2
            // (No weak reference: `Arc`'s own implicit one alone.)
            || (*crate::rc::strong_word(inst).add(1)).load(relaxed) != 1
            || i.c_body.is_set()
            || !i.inline_values.get()
            || i.finalize_ran.get()
            || i.native.get().is_some()
            || i.dict.published().is_some()
            || (*ty).instances_need_finalize()
        {
            return false;
        }
        let (vals, n) = if shape & SLOTS == 0 {
            if !(*i.slots.as_ptr()).is_empty_default() {
                return false;
            }
            match (*i.dict.split_cell().as_ptr()).parts_over(shape) {
                Some((vals, n, cap)) if cap >= (*rack).cap as usize => (vals, n),
                _ => return false,
            }
        } else {
            if (*i.dict.split_cell().as_ptr()).has_block() {
                return false;
            }
            match (*i.slots.as_ptr()).parts_over(shape & !SLOTS) {
                Some(parts) => parts,
                None => return false,
            }
        };
        if !i.deferred.get() {
            // A tracked instance leaves the young set; one in the
            // collector's registry, or whose address something else may
            // know, dies as usual.
            if !i.gc_slot.is_young()
                || crate::weakref_registry::may_have_weakrefs(inst as usize as u64)
                || crate::stdlib::handle_table::may_own(ty as usize)
            {
                return false;
            }
            crate::gc_trace::forget_instance(i, i.gc_slot.get());
            i.deferred.set(true);
        }
        // (The hash recorded for a table it was a key of: a key's, compared
        // before its values are.)
        i.hash_cache.clear();
        // The values go one by one, first to last as the general path
        // drops them. (One can hold the last reference to an instance of
        // this class, which then parks first; none can reach this one.)
        if shape & SLOTS == 0 {
            (*i.dict.split_cell().as_ptr()).set_len(0);
            for k in 0..n {
                crate::drop_hot(vals.add(k).read());
            }
        } else {
            for k in 0..n {
                crate::drop_hot(vals.add(k).replace(Object::Unbound));
            }
        }
        let rack = &mut *rack;
        if rack.shape != shape || rack.len as usize >= ROOM {
            return false;
        }
        let items = rack
            .items
            .get_or_insert_with(|| Box::new([const { MaybeUninit::uninit() }; ROOM]));
        items[rack.len as usize].write(inst);
        rack.len += 1;
        // (Not the last: checked above, and nothing since gave one up that
        // this instance's own reference didn't outlast.)
        if !crate::rc::plain_release(class_owners) {
            rack.len -= 1;
            return false;
        }
        true
    }
}

/// How many dead instances an extension's type keeps.
const PAIRS: usize = 128;

/// What frees the struct of a kept instance whose class is going.
static PAIR_FREE: std::sync::OnceLock<fn(usize)> = std::sync::OnceLock::new();

/// Register the C-API layer's [`PAIR_FREE`]. Idempotent.
pub fn register_pair_free(f: fn(usize)) {
    let _ = PAIR_FREE.set(f);
}

/// Whether `i`, an instance with a C struct which only the caller's
/// reference and the struct's weak one name, is as its class makes them but
/// for what the struct holds.
///
/// # Safety
///
/// The GIL is held.
#[inline]
unsafe fn bare_pair(i: &PyInstance) -> bool {
    // SAFETY: the caller's contract; the reads run no code.
    unsafe {
        let ty = Rc::as_ptr(&*i.class.as_ptr());
        let relaxed = std::sync::atomic::Ordering::Relaxed;
        let owners = crate::rc::strong_word(std::ptr::from_ref(i));
        (*crate::rc::strong_word(ty)).load(relaxed) >= 2
            && (*owners).load(relaxed) == 1
            // (The struct's weak reference, and `Arc`'s own implicit one.)
            && (*owners.add(1)).load(relaxed) == 2
            && i.c_body.is_struct()
            && i.inline_values.get()
            && !i.finalize_ran.get()
            && matches!(
                i.native.get(),
                None | Some(Object::Float(_) | Object::Complex(_))
            )
            && i.dict.published().is_none()
            && (*i.slots.as_ptr()).is_empty_default()
            && !(*ty).instances_need_finalize()
            && !crate::weakref_registry::may_have_weakrefs(
                std::ptr::from_ref(i) as usize as u64,
            )
            && !crate::stdlib::handle_table::may_own(ty as usize)
    }
}

/// Whether `inst`, an instance with a box of C's whose last reference is
/// going, was never more than its class makes it, but for its slots: nothing
/// but `weak` references of the caller's knows it. One that
/// is so leaves the collector's young set.
#[inline]
#[must_use]
pub fn spent_alone(inst: &Rc<PyInstance>, weak: usize) -> bool {
    if cfg!(weavepy_memcheck) || !open() {
        return false;
    }
    let relaxed = std::sync::atomic::Ordering::Relaxed;
    // SAFETY: the bias that `open` asks for is only ever held with the GIL;
    // the reads run no code.
    let alone = unsafe {
        let owners = crate::rc::strong_word(Rc::as_ptr(inst));
        (*owners).load(relaxed) == 1
            // (`Arc`'s own implicit one.)
            && (*owners.add(1)).load(relaxed) == 1 + weak
            && !inst.c_body.is_struct()
            && !inst.finalize_ran.get()
            && inst.native.get().is_none()
            && inst.dict.published().is_none()
            && !inst.cls_raw().instances_need_finalize()
            && !crate::weakref_registry::may_have_weakrefs(Rc::as_ptr(inst) as usize as u64)
    };
    if !alone {
        return false;
    }
    let slot = inst.gc_slot.get();
    if slot != crate::gc_trace::NO_SLOT {
        if !inst.gc_slot.is_young() {
            return false;
        }
        crate::gc_trace::forget_instance(inst, slot);
    }
    inst.hash_cache.clear();
    true
}

/// Whether `inst`, whose last reference is going and which has a C struct,
/// can be kept with it ([`park_pair`]) once the struct's own deallocation
/// has run. An instance that may leaves the collector's young set, and its
/// attributes go (first, as CPython's `subtype_dealloc` has it), their place
/// staying for the class's next instance.
#[must_use]
pub fn pair_may_park(inst: &Rc<PyInstance>) -> bool {
    // SAFETY: the bias `open` asks for is only ever held with the GIL.
    if !open() || !unsafe { bare_pair(inst) } {
        return false;
    }
    let slot = inst.gc_slot.get();
    if slot != crate::gc_trace::NO_SLOT {
        if !inst.gc_slot.is_young() {
            return false;
        }
        crate::gc_trace::forget_instance(inst, slot);
    }
    // SAFETY: nothing else has the instance (`bare_pair`), so that no code
    // that a value's end runs can come to it.
    unsafe {
        if inst.native.get().is_some() {
            // (A number that C keeps in the struct, `bare_pair` found.)
            drop((*Rc::as_ptr(inst).cast_mut()).native.take());
        }
        let split = inst.dict.split_cell().as_ptr();
        if !(*split).is_empty() {
            (*split).clear_values();
        }
    }
    true
}

/// Keep `inst`, which [`pair_may_park`] accepted and whose struct is spent,
/// for its class's next instance. `Err` gives back one that something has
/// come to refer to, or for which there's no room.
#[allow(clippy::missing_errors_doc)]
pub fn park_pair(inst: Rc<PyInstance>) -> Result<(), Rc<PyInstance>> {
    // SAFETY: as in `pair_may_park`.
    unsafe {
        let ty = Rc::as_ptr(&*inst.class.as_ptr());
        if (*(*ty).park.pairs.get()).len() >= PAIRS
            || !open()
            || !bare_pair(&inst)
            || !(*inst.dict.split_cell().as_ptr()).is_empty()
            || inst.gc_slot.get() != crate::gc_trace::NO_SLOT
        {
            return Err(inst);
        }
        inst.hash_cache.clear();
        inst.deferred.set(false);
        // (Not the last: `bare_pair` counted another.)
        if !crate::rc::plain_release(crate::rc::strong_word(ty)) {
            return Err(inst);
        }
        (*(*ty).park.pairs.get()).push(Rc::into_raw(inst));
        Ok(())
    }
}

/// A dead instance of `cls` with its struct ([`park_pair`]).
#[inline]
#[must_use]
pub fn take_pair(cls: &Rc<TypeObject>) -> Option<Rc<PyInstance>> {
    if !open() {
        return None;
    }
    // SAFETY: as in `pair_may_park`; a kept instance is whole but for its
    // class's count, which this restores.
    unsafe {
        let inst = (*cls.park.pairs.get()).pop()?;
        crate::rc::plain_increment(crate::rc::strong_word(Rc::as_ptr(cls)));
        Some(Rc::from_raw(inst))
    }
}

impl ClassPark {
    /// An instance of `ty` (whose park this is) laid out over `shape`, its
    /// deferred tracking on and no value set, with its values' place.
    ///
    /// # Safety
    ///
    /// The GIL is held and [`open`] holds.
    #[inline(always)]
    unsafe fn take(
        &self,
        ty: &Rc<TypeObject>,
        shape: usize,
    ) -> Option<(Rc<PyInstance>, *mut Object)> {
        // SAFETY: the caller's contract; a parked instance is whole but for
        // its class's count, which this restores.
        unsafe {
            let rack = &mut *self.rack.get();
            if rack.len == 0 || rack.shape != shape {
                return self.fresh(ty, shape);
            }
            rack.len -= 1;
            let inst = rack.items.as_ref()?[rack.len as usize].assume_init();
            crate::rc::plain_increment(crate::rc::strong_word(Rc::as_ptr(ty)));
            let vals = if shape & SLOTS == 0 {
                (*(*inst).dict.split_cell().as_ptr()).values_place()
            } else {
                (*(*inst).slots.as_ptr()).values_place()
            };
            Some((Rc::from_raw(inst), vals))
        }
    }

    /// [`Self::take`] with nothing parked: a new instance.
    ///
    /// # Safety
    ///
    /// As [`Self::take`].
    #[inline(never)]
    unsafe fn fresh(
        &self,
        ty: &Rc<TypeObject>,
        shape: usize,
    ) -> Option<(Rc<PyInstance>, *mut Object)> {
        // SAFETY: the caller's contract; the instance is unshared.
        unsafe {
            if (*self.rack.get()).shape != shape {
                return None;
            }
            let inst = PyInstance::new_deferred(ty.clone());
            if inst.dict.published().is_some() {
                return None;
            }
            let vals = if shape & SLOTS == 0 {
                let keys = ty.shared_keys.get()?;
                let split = &mut *inst.dict.split_cell().as_ptr();
                split.lay_over(|| ty.shared_keys.share(), keys.len());
                let (vals, n, cap) = split.parts_over(shape)?;
                if n != 0 || cap < (*self.rack.get()).cap as usize {
                    return None;
                }
                vals
            } else {
                (*inst.slots.as_ptr()).parts_over(shape & !SLOTS)?.0
            };
            Some((inst, vals))
        }
    }

    /// The shape of `ty`'s instances (see [`Rack::shape`]) with their first
    /// `fields` values, or all, and the room those need. `None` for a class
    /// with a layout nothing here takes, or fewer.
    fn layout(ty: &TypeObject, fields: Option<usize>) -> Option<(usize, u32)> {
        let laid_out = ty
            .slot_layout
            .get()
            .and_then(Option::as_ref)
            .filter(|_| ty.declares_slots.get());
        match laid_out {
            Some(layout) => {
                let word = crate::shared_value::SharedSlice::word(layout);
                (fields.unwrap_or(0) <= layout.len()).then_some((word | SLOTS, 0))
            }
            // (A class whose instances have a dictionary of their own and
            // slots of a base's stays with the general construction.)
            None if ty.slot_layout.get().is_some_and(Option::is_some) => None,
            None => {
                let keys = ty.shared_keys.get()?;
                let fields = fields.unwrap_or(keys.len());
                (fields <= keys.len()).then_some((std::ptr::from_ref(keys) as usize, fields as u32))
            }
        }
    }

    /// Park `ty`'s instances (whose park this is) from here on, whatever
    /// their `__init__` does: their shape, for [`Self::blank`]; `0` for a
    /// class whose instances don't park.
    #[cold]
    #[inline(never)]
    pub(crate) fn adopt(&self, ty: &TypeObject) -> usize {
        match Self::layout(ty, None) {
            Some((shape, cap)) if shape & SLOTS != 0 || cap > 0 => {
                // SAFETY: under the GIL, with no view of the cell live.
                // What emptying the rack frees runs no code.
                unsafe { (*self.rack.get()).suit(shape, cap) };
                shape
            }
            _ => 0,
        }
    }

    /// A new instance of `ty` (whose park this is) with nothing set, laid
    /// out over `shape` where it can be.
    ///
    /// # Safety
    ///
    /// The GIL is held; `ty` is a class of Python's, with no finalizer.
    #[inline]
    pub(crate) unsafe fn blank(&self, ty: &Rc<TypeObject>, shape: usize) -> Rc<PyInstance> {
        if shape != 0 && open() {
            // SAFETY: the caller's contract; `open` was just asked. A split
            // instance's values count from none, a laid-out one's are all
            // unset.
            if let Some((inst, _)) = unsafe { self.take(ty, shape) } {
                return inst;
            }
        }
        PyInstance::new_deferred(ty.clone())
    }

    /// Whether calls with `argc` arguments already have their
    /// [`QuickInit`] at the class version `ver`.
    #[inline]
    pub(crate) fn knows<V>(&self, ver: &V, argc: usize) -> bool
    where
        u64: PartialEq<V>,
    {
        // SAFETY: a read under the GIL.
        let q = unsafe { &*self.quick[argc & 1].get() };
        let (refused, n) = self.refused.get();
        (q.ver == *ver && q.argc as usize == argc) || (refused == *ver && n == argc)
    }

    /// Remember that such calls have none.
    pub(crate) fn refuse(&self, ver: u64, argc: usize) {
        self.refused.set((ver, argc));
    }

    /// Remember that a call of `ty` (whose park this is, at version `ver`)
    /// with `argc` arguments fills a new instance as `f` says; `defaults`,
    /// whether by defaults of the function's.
    #[cold]
    #[inline(never)]
    pub(crate) fn learn(
        &self,
        ty: &TypeObject,
        ver: u64,
        argc: usize,
        f: QuickFields,
        defaults: bool,
    ) {
        let QuickFields {
            dest,
            rest,
            fresh,
            fields,
            room,
        } = f;
        if !open()
            || ver == 0
            || argc > FIELDS
            || dest.len() != argc
            || ty.instances_need_finalize()
        {
            return;
        }
        let Some((shape, cap)) = Self::layout(ty, Some(fields)) else {
            return;
        };
        let cap = if shape & SLOTS == 0 {
            cap.max(room as u32)
        } else {
            cap
        };
        let mut places = [0u8; FIELDS];
        places[..argc].copy_from_slice(&dest);
        // SAFETY: under the GIL, with no view of either cell live. What
        // emptying the rack or replacing `rest` frees runs no code (the
        // parked instances hold no values, and `rest` holds constants and
        // defaults that their function holds too).
        let old = unsafe {
            (*self.rack.get()).suit(shape, cap);
            std::mem::replace(
                &mut *self.quick[argc & 1].get(),
                QuickInit {
                    ver,
                    gen: 0,
                    shape,
                    argc: argc as u32,
                    fields: fields as u32,
                    dest: places,
                    defaults,
                    rest,
                    fresh,
                },
            )
        };
        drop(old);
    }
}

impl crate::Interpreter {
    /// The instance a call of `ty` with the `argc` arguments at `args`
    /// makes, when an earlier construction of this class version left a
    /// [`QuickInit`] for it: its fields filled, no `__init__` run. `None`
    /// has taken nothing.
    ///
    /// # Safety
    ///
    /// The GIL is held, `args` points at `argc` live values, which an
    /// answer has moved out, and `depth_cell` is this thread's.
    #[inline]
    pub(crate) unsafe fn quick_construct(
        &self,
        ty: &Rc<TypeObject>,
        args: *const Object,
        argc: usize,
        depth_cell: *const std::cell::Cell<usize>,
    ) -> Option<Object> {
        // SAFETY: the caller's contract.
        unsafe {
            self.quick_construct_with(ty, argc, depth_cell, |j, place| {
                let v = args.add(j);
                let atomic = (*v).is_gc_atomic();
                std::ptr::copy_nonoverlapping(v, place, 1);
                atomic
            })
        }
    }

    /// [`Self::quick_construct`], whose argument `j` (from 0) `fill` puts
    /// in an uninitialized field, saying whether it's atomic to the
    /// collector: once each, in order, and only for an answer.
    ///
    /// # Safety
    ///
    /// As [`Self::quick_construct`]; `fill` initializes the field and runs
    /// no Python code.
    #[inline(always)]
    pub(crate) unsafe fn quick_construct_with(
        &self,
        ty: &Rc<TypeObject>,
        argc: usize,
        depth_cell: *const std::cell::Cell<usize>,
        fill: impl Fn(usize, *mut Object) -> bool,
    ) -> Option<Object> {
        // SAFETY: the caller's contract; nothing below runs code while a
        // view of the class's cells lives.
        unsafe {
            let q = &mut *ty.park.quick[argc & 1].get();
            if q.ver != ty.attr_version.peek() || q.argc as usize != argc || !open() {
                return None;
            }
            // (Every check `Interpreter::store_init_call` makes that the
            // version and the open gates don't settle holds for a loop
            // generation; what isn't so is asked each time.)
            if q.gen != crate::hot_gates::loop_gen() && !self.quick_again(ty, q) {
                return None;
            }
            if (*depth_cell).get() >= crate::recursion::recursion_limit() {
                return None;
            }
            // The plan of this version holds the `__init__` proved, or none
            // to run.
            let (ver, plan) = ty.instance_plan.peek()?.as_ref()?;
            if *ver != q.ver {
                return None;
            }
            match plan.lean_init.as_ref() {
                Some((init, code)) => {
                    if !std::ptr::eq(Rc::as_ptr(&*init.code.as_ptr()), Rc::as_ptr(code))
                        || (q.defaults && init.defaults_maybe_overridden())
                    {
                        return None;
                    }
                }
                None if plan.bare_alloc => {}
                None => return None,
            }
            // (Empty containers count toward a collection, which the full
            // call runs once it's due.)
            if !q.fresh.is_empty()
                && (crate::gc_trace::auto_collect_due()
                    || crate::stdlib::testinternalcapi_mod::reftrace_print_active())
            {
                return None;
            }
            let (inst, vals) = ty.park.take(ty, q.shape)?;
            // (Fields all unset: nothing to drop.)
            let mut atomic = q.fresh.is_empty();
            for j in 0..argc {
                atomic &= fill(j, vals.add(usize::from(q.dest[j & (FIELDS - 1)])));
            }
            for (d, v) in &q.rest {
                vals.add(usize::from(*d)).write(crate::clone_hot(v));
            }
            for &(d, dict) in &q.fresh {
                let v = if dict {
                    Object::Dict(Rc::new(crate::sync::RefCell::new(
                        crate::object::DictData::with_capacity_and_hasher(
                            0,
                            crate::fasthash::FxBuildHasher,
                        ),
                    )))
                } else {
                    Object::new_list(Vec::new())
                };
                crate::gc_trace::track(&v);
                vals.add(usize::from(d)).write(v);
            }
            if q.shape & SLOTS == 0 {
                (*inst.dict.split_cell().as_ptr()).set_len(q.fields as usize);
            }
            // The write barrier, once.
            if !atomic {
                inst.ensure_gc_tracked();
            }
            Some(Object::Instance(inst))
        }
    }

    /// Whether `q`, of the class `ty`, may be used now, by the checks that
    /// hold for a loop generation: they aren't made again in this one,
    /// unless a greenlet was ever made or the class's metaclass is one of
    /// Python's, which are asked at every call.
    #[inline(never)]
    fn quick_again(&self, ty: &TypeObject, q: &mut QuickInit) -> bool {
        match self.constructs_quietly(ty) {
            Some(Some(gen)) => {
                q.gen = gen;
                true
            }
            Some(None) => true,
            None => false,
        }
    }

    /// Whether `ty` may be constructed with no frame for its call now, by
    /// what no class version tells: `Some`, with the loop generation the
    /// answer holds for if it holds for one.
    #[inline(never)]
    pub(crate) fn constructs_quietly(&self, ty: &TypeObject) -> Option<Option<u64>> {
        let gen = self.lean_snapshot()?;
        if !self.inline_calls_ok()
            || crate::stdlib::tracemalloc_real::is_tracking()
            || crate::stdlib::testinternalcapi_mod::nomem_enabled()
            || !Self::metaclass_calls_like_type(ty)
        {
            return None;
        }
        let holds = Self::plain_metaclass(ty) && !crate::stdlib::greenlet_native::greenlets_ever();
        Some(holds.then_some(gen))
    }

    /// Leave a [`QuickInit`] for the next calls of `ty`, a class with neither
    /// an `__init__` nor a `__new__`, whose plan is `plan` (see
    /// `InstancePlan::bare_alloc`): nothing set, and room for the names that
    /// its instances were given after theirs. (Not before one was: the
    /// values have no names to be laid out over.)
    #[inline]
    pub(crate) fn learn_bare(ty: &TypeObject, plan: &InstancePlan) {
        let room = ty.shared_keys.get().map_or(0, |keys| keys.len());
        if ty.park.knows(&ty.attr_version.peek(), 0) || (room == 0 && !ty.declares_slots.get()) {
            return;
        }
        Self::learn_bare_with(ty, plan, room);
    }

    #[cold]
    #[inline(never)]
    fn learn_bare_with(ty: &TypeObject, plan: &InstancePlan, room: usize) {
        let ver = ty.attr_version.stamp();
        // SAFETY: a guard-free read under the GIL; only compared.
        let own = unsafe { ty.instance_plan.peek() }
            .and_then(Option::as_ref)
            .is_some_and(|(v, p)| *v == ver && std::ptr::eq(Rc::as_ptr(p), plan));
        if !own || !plan.bare_alloc || ty.flags.is_builtin || ty.native_kind.get() != 0 {
            return;
        }
        let none = QuickFields {
            dest: Vec::new(),
            rest: Vec::new(),
            fresh: Vec::new(),
            fields: 0,
            room,
        };
        ty.park.learn(ty, ver, 0, none, false);
        if ty.park.knows(&ver, 0) {
            // (Compiled code's class dispatch builds the next one.)
            ty.store_ctor.set(ver);
        } else {
            ty.park.refuse(ver, 0);
        }
    }

    /// Leave a [`QuickInit`] for the next calls of `ty` with `argc`
    /// arguments (`missing` defaults filling the rest), after its
    /// store-only `__init__` `init` of code `code` made an instance by
    /// `plan`.
    pub(crate) fn learn_quick_init(
        ty: &TypeObject,
        plan: &InstancePlan,
        init: &PyFunction,
        code: &weavepy_compiler::CodeObject,
        argc: usize,
        missing: usize,
    ) {
        // (What is kept under the version is no plain value of the class's.)
        let ver = ty.attr_version.stamp();
        if ty.park.knows(&ver, argc) || !matches!(plan.native, crate::types::NativeKind::Plain) {
            return;
        }
        // (The class's own plan, not one with a trivial `__new__` set
        // aside, which holds call by call.)
        // SAFETY: a guard-free read under the GIL; only compared.
        let own = unsafe { ty.instance_plan.peek() }
            .and_then(Option::as_ref)
            .is_some_and(|(v, p)| *v == ver && std::ptr::eq(Rc::as_ptr(p), plan));
        if !own || ty.flags.is_builtin || ty.native_kind.get() != 0 {
            return;
        }
        match crate::quick_init_fields(plan, init, code, argc, missing) {
            Some(f) => ty.park.learn(ty, ver, argc, f, missing != 0),
            // (Once the stores are proved, nothing more is to come.)
            None if plan.store_init.load(std::sync::atomic::Ordering::Relaxed) == 1 => {
                ty.park.refuse(ver, argc);
            }
            None => {}
        }
    }
}
