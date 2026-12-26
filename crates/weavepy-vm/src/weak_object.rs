//! A non-owning reference to any heap-backed [`Object`].
//!
//! The cycle collector and the weak-reference registry hold their targets
//! through this type, so neither keeps an object alive: an object dies by
//! reference count the moment its last strong owner goes, as in CPython,
//! and the collector only has to find and break cycles.
//!
//! The weak handle keeps the allocation (not the payload) reserved, so an
//! object's address can't be reused while a handle to it exists. That's
//! what lets the collector and the registry key their tables by address.

use crate::object::Object;
use crate::shared_value::ThinWeak;
use crate::sync::{Rc, Weak};

macro_rules! weak_object {
    ($($variant:ident),* $(,)?) => {
        /// A weak handle on a heap-backed [`Object`]; see the module docs.
        ///
        /// `repr(C, u8)`, with one pointer in every variant: a tag byte,
        /// then the pointer a word on (see [`Self::into_parts`]).
        #[allow(missing_debug_implementations)]
        #[repr(C, u8)]
        pub enum WeakObject {
            Tuple(ThinWeak<crate::tuple_storage::TupleStorage>),
            $($variant(weak_object!(@payload $variant)),)*
        }

        const _: () = assert!(std::mem::size_of::<WeakObject>() == 16);

        impl WeakObject {
            /// The tag of [`Self::Tuple`], whose handle points past the
            /// counts of its allocation (the others' point at them).
            pub(crate) const TUPLE: u8 = 0;

            /// The weak count of the allocation, right before the payload.
            #[inline(always)]
            pub(crate) fn weak_count_word(&self) -> *const std::sync::atomic::AtomicUsize {
                (self.addr() - std::mem::size_of::<usize>()) as *const _
            }

            /// The handle as its variant's tag and its pointer (never `0`),
            /// for a table that packs them beside other fields.
            #[inline]
            #[allow(clippy::cast_ptr_alignment)]
            pub(crate) fn into_parts(self) -> (u8, usize) {
                let this = std::mem::ManuallyDrop::new(self);
                let p = std::ptr::from_ref(&*this).cast::<u8>();
                // SAFETY: `repr(C, u8)`: the tag is the first byte, and
                // every variant's payload is one pointer, a word on.
                unsafe { (p.read(), p.add(8).cast::<usize>().read()) }
            }

            /// The handle [`Self::into_parts`] split.
            ///
            /// # Safety
            ///
            /// `tag` and `ptr` came from `into_parts`, and the handle they
            /// own is rebuilt (and so released) once.
            #[inline]
            #[allow(clippy::cast_ptr_alignment)]
            pub(crate) unsafe fn from_parts(tag: u8, ptr: usize) -> Self {
                let mut out = std::mem::MaybeUninit::<Self>::uninit();
                let p = out.as_mut_ptr().cast::<u8>();
                // SAFETY: as `into_parts`; the caller's contract.
                unsafe {
                    p.write(tag);
                    p.add(8).cast::<usize>().write(ptr);
                    out.assume_init()
                }
            }

            /// A weak handle on `obj`, or `None` for a value with no heap
            /// allocation of its own (scalars, strings, bytes).
            pub fn new(obj: &Object) -> Option<Self> {
                Some(match obj {
                    Object::Tuple(t) => Self::Tuple(crate::shared_value::ThinArc::downgrade(t)),
                    $(Object::$variant(rc) => Self::$variant(Rc::downgrade(rc)),)*
                    _ => return None,
                })
            }

            /// The object, while it is alive.
            pub fn upgrade(&self) -> Option<Object> {
                Some(match self {
                    Self::Tuple(w) => Object::Tuple(w.upgrade()?),
                    $(Self::$variant(w) => Object::$variant(w.upgrade()?),)*
                })
            }

            /// The number of strong owners left (0 once the object died).
            #[inline]
            pub fn strong_count(&self) -> usize {
                match self {
                    Self::Tuple(w) => w.strong_count(),
                    $(Self::$variant(w) => w.strong_count(),)*
                }
            }

            /// Whether the object has died.
            #[inline]
            pub fn is_dead(&self) -> bool {
                self.strong_count() == 0
            }

            /// Run `f` on the object, while it is alive, through a handle
            /// that takes no reference (`None` once it died).
            ///
            /// # Safety
            ///
            /// Nothing `f` does may release the object's last reference.
            #[inline]
            pub unsafe fn with_borrowed<R>(&self, f: impl FnOnce(&Object) -> R) -> Option<R> {
                if self.is_dead() {
                    return None;
                }
                // SAFETY: the payload is alive (its strong count isn't
                // zero) and stays so, per the caller.
                Some(unsafe { self.with_live(f) })
            }

            /// [`Self::with_borrowed`] for an object the caller knows is
            /// alive.
            ///
            /// # Safety
            ///
            /// The object must be alive, and nothing `f` does may release
            /// its last reference.
            #[inline]
            pub unsafe fn with_live<R>(&self, f: impl FnOnce(&Object) -> R) -> R {
                // SAFETY: the payload is alive and stays so, per the
                // caller, and the view is never dropped, so it releases
                // nothing.
                let obj = std::mem::ManuallyDrop::new(unsafe {
                    match self {
                        Self::Tuple(w) => {
                            Object::Tuple(std::mem::ManuallyDrop::into_inner(w.borrowed_arc()))
                        }
                        $(Self::$variant(w) => Object::$variant(Rc::from_raw(w.as_ptr())),)*
                    }
                });
                f(&obj)
            }

            /// The payload's address, as [`Object::payload_addr`] reports
            /// it for a strong owner (valid after the object died: the
            /// handle keeps the allocation).
            #[inline]
            pub fn addr(&self) -> usize {
                match self {
                    Self::Tuple(w) => w.addr(),
                    $(Self::$variant(w) => w.as_ptr().cast::<()>() as usize,)*
                }
            }
        }
    };
    (@payload Long) => { Weak<num_bigint::BigInt> };
    (@payload Complex) => { Weak<crate::object::PyComplex> };
    (@payload List) => { Weak<crate::sync::RefCell<Vec<Object>>> };
    (@payload Dict) => { Weak<crate::sync::RefCell<crate::object::DictData>> };
    (@payload Range) => { Weak<crate::object::Range> };
    (@payload Function) => { Weak<crate::object::PyFunction> };
    (@payload Builtin) => { Weak<crate::object::BuiltinFn> };
    (@payload BoundMethod) => { Weak<crate::object::BoundMethod> };
    (@payload Code) => { Weak<weavepy_compiler::CodeObject> };
    (@payload Cell) => { Weak<crate::sync::RefCell<Object>> };
    (@payload Iter) => { Weak<crate::sync::RefCell<crate::object::PyIterator>> };
    (@payload Slice) => { Weak<crate::object::PySlice> };
    (@payload Type) => { Weak<crate::types::TypeObject> };
    (@payload Instance) => { Weak<crate::types::PyInstance> };
    (@payload Module) => { Weak<crate::object::PyModule> };
    (@payload Generator) => { Weak<crate::object::PyGenerator> };
    (@payload Coroutine) => { Weak<crate::object::PyGenerator> };
    (@payload AsyncGenerator) => { Weak<crate::object::PyGenerator> };
    (@payload AsyncGenAwait) => { Weak<crate::object::AsyncGenAwait> };
    (@payload ByteArray) => { Weak<crate::sync::RefCell<Vec<u8>>> };
    (@payload Set) => { Weak<crate::sync::RefCell<crate::object::SetData>> };
    (@payload FrozenSet) => { Weak<crate::object::FrozenSetObj> };
    (@payload File) => { Weak<crate::object::PyFile> };
    (@payload Property) => { Weak<crate::object::PyProperty> };
    (@payload StaticMethod) => { Weak<crate::object::MethodWrapper> };
    (@payload ClassMethod) => { Weak<crate::object::MethodWrapper> };
    (@payload SlotDescriptor) => { Weak<crate::object::SlotDescriptor> };
    (@payload Frame) => { Weak<crate::object::PyFrame> };
    (@payload Traceback) => { Weak<crate::object::PyTraceback> };
    (@payload MemoryView) => { Weak<crate::object::PyMemoryView> };
    (@payload MappingProxy) => { Weak<crate::sync::RefCell<crate::object::DictData>> };
    (@payload MappingProxyObj) => { Weak<Object> };
    (@payload DictView) => { Weak<crate::object::PyDictView> };
    (@payload SimpleNamespace) => { Weak<crate::sync::RefCell<crate::object::DictData>> };
    (@payload LazyIter) => { Weak<crate::object::PyLazyIter> };
    (@payload Capsule) => { Weak<crate::object::PyCapsuleSoul> };
    (@payload Foreign) => { Weak<crate::foreign::PyForeignSoul> };
}

weak_object!(
    Long,
    Complex,
    List,
    Dict,
    Range,
    Function,
    Builtin,
    BoundMethod,
    Code,
    Cell,
    Iter,
    Slice,
    Type,
    Instance,
    Module,
    Generator,
    Coroutine,
    AsyncGenerator,
    AsyncGenAwait,
    ByteArray,
    Set,
    FrozenSet,
    File,
    Property,
    StaticMethod,
    ClassMethod,
    SlotDescriptor,
    Frame,
    Traceback,
    MemoryView,
    MappingProxy,
    MappingProxyObj,
    DictView,
    SimpleNamespace,
    LazyIter,
    Capsule,
    Foreign,
);
