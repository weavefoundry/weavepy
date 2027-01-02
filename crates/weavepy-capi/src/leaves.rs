//! C's calls of the VM's native functions that run no Python code.
//!
//! uvloop keeps its callbacks in a `deque`: `append` and `popleft` for each,
//! called as any object's methods are. What such a method does is a few
//! instructions; finding it, and making the call as if it could run anything,
//! was fifteen hundred. Which function a class has under a name is remembered
//! here for as long as the class stays as it is, and one whose body runs no
//! Python code (see [`LeafBody`]) is run on the arguments where they are.

use std::mem::ManuallyDrop;

use weavepy_vm::object::{BuiltinFn, Object};
use weavepy_vm::sync::{Rc, Weak};
use weavepy_vm::types::PyInstance;
use weavepy_vm::{Interpreter, LeafBody};

use crate::lock::GilMutex;
use crate::object::PyObject;
use crate::types;

/// The most arguments of such a call, after its receiver.
const MOST: usize = 3;

/// What a class has under a name.
struct Method {
    /// The class's address and version, and the name's address.
    class: usize,
    version: u64,
    name: usize,
    /// (So that no other name is there.)
    _name: Object,
    /// The function, which the class holds while it has this version.
    found: Found,
}

/// The words of a value that something else holds.
type Words = std::mem::MaybeUninit<[u64; size_of::<Object>() / 8]>;
const _: () = assert!(size_of::<Words>() == size_of::<Object>() && align_of::<Object>() <= 8);

/// A function that a class has under a name.
#[derive(Clone, Copy)]
enum Found {
    /// A native one, and what of it runs no Python code.
    Native(*const BuiltinFn, LeafBody),
    /// One written in Python: the words of the value that the class holds.
    Python(Words),
    /// A call has to look at the object for it.
    Ask,
}

/// What is known of a function.
struct Known {
    /// (Which keeps its place from another's use.)
    of: Weak<BuiltinFn>,
    /// Whether a method bound it.
    bound: bool,
    body: Option<LeafBody>,
}

const METHODS: usize = 128;
const FUNCTIONS: usize = 64;

struct Tables {
    methods: [Option<Method>; METHODS],
    functions: [Option<Known>; FUNCTIONS],
}

// SAFETY: a `Method`'s pointer is only followed for a class that has the
// version it was found for, by a thread that has the GIL.
unsafe impl Send for Tables {}

static TABLES: GilMutex<Tables> = GilMutex::new(Tables {
    methods: [const { None }; METHODS],
    functions: [const { None }; FUNCTIONS],
});

/// The key of `__len__`, which is looked up on the class alone.
const LEN: usize = 1;

/// The arguments of a call: lent by what C has them in, where that has them.
struct Lent {
    all: [ManuallyDrop<Object>; MOST + 1],
    n: usize,
    /// Which are the call's own, a bit for each.
    own: u8,
}

impl Lent {
    /// # Safety
    /// `args` must hold `nargs` live pointers, [`MOST`] at most, which like
    /// `recv` outlive this.
    #[inline(always)]
    unsafe fn new(recv: Option<&Object>, args: *const *mut PyObject, nargs: usize) -> Self {
        let mut all = [const { ManuallyDrop::new(Object::None) }; MOST + 1];
        let (mut n, mut own) = (0, 0);
        if let Some(recv) = recv {
            // SAFETY: a second handle that is never dropped.
            all[0] = ManuallyDrop::new(unsafe { std::ptr::read(recv) });
            n = 1;
        }
        for k in 0..nargs {
            let (value, is_own) = unsafe { crate::peek::Arg::new(*args.add(k)) }.into_parts();
            all[n] = value;
            own |= u8::from(is_own) << n;
            n += 1;
        }
        Self { all, n, own }
    }

    #[inline(always)]
    fn get(&self) -> &[Object] {
        // SAFETY: `ManuallyDrop` has its value's layout, and the first `n`
        // are set.
        unsafe { std::slice::from_raw_parts(self.all.as_ptr().cast::<Object>(), self.n) }
    }
}

impl Drop for Lent {
    #[inline(always)]
    fn drop(&mut self) {
        let mut own = self.own;
        while own != 0 {
            let k = own.trailing_zeros() as usize;
            own &= own - 1;
            // SAFETY: the call's own, dropped once.
            unsafe { ManuallyDrop::drop(&mut self.all[k]) };
        }
    }
}

/// `b(recv, *args)`, `body` what of it runs no Python code. `None`, with
/// nothing done, where that isn't enough for these arguments.
///
/// # Safety
/// `args` must hold `nargs` live pointers, and something hold `b`.
#[inline]
unsafe fn run(
    b: &BuiltinFn,
    body: LeafBody,
    recv: Option<&Object>,
    args: *const *mut PyObject,
    nargs: usize,
) -> Option<*mut PyObject> {
    if nargs > MOST {
        return None;
    }
    let result = crate::interp::with_native_body(|| {
        let args = unsafe { Lent::new(recv, args, nargs) };
        body.run(b, args.get())
    })?;
    Some(match result {
        Ok(Object::None) => crate::singletons::none_ptr(),
        result => crate::abstract_::hand_result(result),
    })
}

/// What the class of `inst` (which `recv` is) has under the name whose
/// address is `key`, found by `find` where it isn't known.
#[inline(always)]
fn method_of(
    inst: &PyInstance,
    key: usize,
    name: impl FnOnce() -> Object,
    find: impl FnOnce() -> Option<Object>,
    recv: &Object,
) -> Found {
    let Some(tables) = TABLES.alone() else {
        return Found::Ask;
    };
    let (at, version) =
        inst.with_cls(|class| (Rc::as_ptr(class) as usize, class.attr_version.stamp()));
    let slot = ((at >> 4) ^ (at >> 11) ^ (key >> 4) ^ (key << 2)) % METHODS;
    // SAFETY: the GIL is held, and nothing here runs code while the entry is
    // read.
    if let Some(m) = unsafe { &(*tables).methods[slot] } {
        if m.class == at && m.version == version && m.name == key {
            return m.found;
        }
    }
    let found = match find() {
        Some(Object::Builtin(b)) => LeafBody::of(&b, Some(recv)).map_or(Found::Ask, |body| {
            Found::Native(std::ptr::from_ref(&*b), body)
        }),
        // SAFETY: a second handle that is never dropped.
        Some(f @ Object::Function(_)) => {
            Found::Python(unsafe { std::ptr::read(std::ptr::from_ref(&f).cast()) })
        }
        _ => Found::Ask,
    };
    let entry = Method {
        class: at,
        version,
        name: key,
        _name: name(),
        found,
    };
    // SAFETY: as above; what goes is a string.
    drop(unsafe { (*tables).methods[slot].replace(entry) });
    found
}

/// `receiver.name(*args)`, `receiver` an instance of a class of Python's whose
/// method is a native one that runs no Python code (`deque.append`), or one
/// written in Python. `None`, with nothing done, for any other.
///
/// # Safety
/// `receiver` must be live, and `args` hold `nargs` live pointers.
#[inline]
pub(crate) unsafe fn call_method(
    receiver: *mut PyObject,
    name: &Object,
    args: *const *mut PyObject,
    nargs: usize,
) -> Option<*mut PyObject> {
    let Object::Str(text) = name else {
        return None;
    };
    let recv = unsafe { crate::peek::instance_of(receiver) }?;
    let Object::Instance(inst) = recv else {
        return None;
    };
    let found = method_of(
        inst,
        text.as_ptr() as usize,
        || name.clone(),
        || Interpreter::method_quick(recv, name),
        recv,
    );
    // (What depends on the object and not on its class.)
    if matches!(found, Found::Ask) || !Interpreter::method_unhidden(inst, text) {
        return None;
    }
    match found {
        // SAFETY: the class has the version that it was found for, and holds
        // it; nothing that the body does can change a class.
        Found::Native(b, body) => unsafe { run(&*b, body, Some(recv), args, nargs) },
        Found::Python(f) => {
            // SAFETY: as above, and the call takes its own reference before
            // it runs what could change one.
            let f = unsafe { &*f.as_ptr().cast::<Object>() };
            let recv = recv.clone();
            let arg = |k| unsafe { crate::object::clone_object(*args.add(k)) };
            let result = crate::vectorcall::call_vm(f, Some(&recv), nargs, &[], arg);
            unsafe {
                crate::vectorcall::sync_sizes(&receiver, 1);
                crate::vectorcall::sync_sizes(args, nargs);
            }
            Some(result)
        }
        Found::Ask => None,
    }
}

/// `len(o)`, `o` an instance of a class of Python's whose `__len__` is native
/// and runs no Python code. `None`, with nothing done, for any other.
///
/// # Safety
/// `o` must be live.
#[inline]
pub(crate) unsafe fn length(o: *mut PyObject) -> Option<isize> {
    let recv = unsafe { crate::peek::instance_of(o) }?;
    let Object::Instance(inst) = recv else {
        return None;
    };
    let found = method_of(
        inst,
        LEN,
        || Object::None,
        || match inst.with_cls(|class| class.lookup("__len__")) {
            Some(b @ Object::Builtin(_)) if inst.native.get().is_none() => Some(b),
            _ => None,
        },
        recv,
    );
    let Found::Native(b, body) = found else {
        return None;
    };
    if inst.native.get().is_some() {
        return None;
    }
    // SAFETY: as in `call_method`.
    match body.run(unsafe { &*b }, std::slice::from_ref(recv)) {
        Some(Ok(Object::Int(n))) if n >= 0 => isize::try_from(n).ok(),
        _ => None,
    }
}

/// `callable(*args)`, `callable` a native function of the VM's that runs no
/// Python code, or a method that binds one to an object. `None`, with nothing
/// done, for anything else.
///
/// # Safety
/// `callable` must be a live object of ours, and `args` hold `nargs` live
/// pointers.
#[inline]
pub(crate) unsafe fn call(
    callable: *mut PyObject,
    args: *const *mut PyObject,
    nargs: usize,
) -> Option<*mut PyObject> {
    let ty = unsafe { (*callable).ob_type };
    let method = std::ptr::eq(ty, types::PyMethod_Type.as_ptr());
    if !method && !std::ptr::eq(ty, types::PyCFunction_Type.as_ptr()) {
        return None;
    }
    // SAFETY: the caller's; one of these types has a prefix.
    let (b, recv) = match unsafe { &(*crate::mirror::prefix_of(callable)).obj } {
        Object::Builtin(b) => (b, None),
        Object::BoundMethod(bm) if !bm.redispatch_descriptor => {
            match (&bm.function, &bm.receiver) {
                (Object::Builtin(b), recv @ Object::Instance(i)) if i.native.get().is_none() => {
                    (b, Some(recv))
                }
                _ => return None,
            }
        }
        _ => return None,
    };
    let tables = TABLES.alone()?;
    let at = Rc::as_ptr(b) as usize;
    let slot = ((at >> 4) ^ (at >> 11)) % FUNCTIONS;
    // SAFETY: as in `method_of`.
    let body = match unsafe { &(*tables).functions[slot] } {
        Some(k) if k.of.as_ptr() as usize == at && k.bound == recv.is_some() => k.body,
        _ => {
            let body = LeafBody::of(b, recv);
            let entry = Known {
                of: Rc::downgrade(b),
                bound: recv.is_some(),
                body,
            };
            // SAFETY: as above; a weak reference that goes frees its
            // function's place at most.
            drop(unsafe { (*tables).functions[slot].replace(entry) });
            body
        }
    }?;
    // (The caller holds the function through the callable.)
    let held = b.clone();
    unsafe { run(&held, body, recv, args, nargs) }
}
