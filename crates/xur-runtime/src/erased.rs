//! A type-erased owned value, held by its facet [`Shape`] rather than a
//! concrete Rust type.
//!
//! Native objects normally store their Rust value as `Box<dyn Any + Send>`,
//! which needs the concrete type `T` to construct. The reflection walk, though,
//! only ever has a `&'static Shape` for the types it discovers (a field of a
//! field of a root is never named as a `T` in any call), so it cannot build
//! that box. [`ErasedValue`] fills the gap: it owns a heap allocation sized by
//! the shape, populated by the shape's `clone_into` vtable, dropped by its
//! `drop_in_place` vtable, and read through [`facet::Peek`] — no `T` required.
//!
//! # `Send` safety
//!
//! An [`ErasedValue`] is `Send` by an `unsafe impl`. Nothing about a value
//! can be checked for it at runtime (a derived shape does not record `Send`
//! in its `marker_traits`), so the guarantee comes from how a type gets to
//! be held this way at all: only values of a *registered* type are, and
//! every way of registering one vouches for `Send`.
//!
//! - [`ty`](crate::registry::ModuleBuilder::ty),
//!   [`ty_named`](crate::registry::ModuleBuilder::ty_named),
//!   [`ty_borrowing`](crate::registry::ModuleBuilder::ty_borrowing) and
//!   [`reflect_type`](crate::registry::ModuleBuilder::reflect_type) take the
//!   type and require `T: Send`.
//! - [`reflect_shape`](crate::registry::ModuleBuilder::reflect_shape) takes
//!   only a shape and is `unsafe`: its caller promises the same. A walk over
//!   a library's types relies on `Send` being structural, as every field and
//!   element reachable through a `Send` value is `Send` too.
//!
//! So whichever way a value arrives ([`from_value`](ErasedValue::from_value)
//! moving it in, or [`clone_from_peek`](ErasedValue::clone_from_peek)
//! copying it out of a larger value), it is of a type known to be `Send`.
//! Like a `Box<dyn Any + Send>`, an `ErasedValue` is only ever used behind
//! the owning `NativeObject`'s mutex, so it needs `Send` but not `Sync`.

use std::alloc::Layout;
use std::ptr::NonNull;

use facet::{Facet, Peek, PtrConst, PtrMut, Shape, ShapeLayout};

/// An owned value of a Rust type known only by its facet [`Shape`].
pub struct ErasedValue {
    /// Owning pointer to a `layout`-sized, `shape`-typed, initialised value.
    ptr: NonNull<u8>,
    shape: &'static Shape,
    layout: Layout,
}

// SAFETY: an `ErasedValue` only ever holds a value of a registered type, and
// registering a type requires (or, for `reflect_shape`, has the caller
// promise) that it is `Send`; see the module docs. It is not `Sync`: it is
// used only behind the owning `NativeObject`'s mutex, never shared by
// reference.
unsafe impl Send for ErasedValue {}

impl std::fmt::Debug for ErasedValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ErasedValue({})", self.shape)
    }
}

impl ErasedValue {
    /// Moves `value` into a fresh owned allocation, erasing it to its shape.
    /// Unlike [`clone_from_peek`](Self::clone_from_peek) this needs no `Clone`
    /// — it takes ownership — so it is the constructor for the type-known
    /// boundary (`ty::<T>`, native-function returns) and for values that borrow
    /// kept-alive memory.
    pub fn from_value<T: Facet<'static> + Send + 'static>(value: T) -> Self {
        let layout = Layout::new::<T>();
        let ptr = alloc_for(layout);
        // SAFETY: `ptr` is freshly allocated and aligned for `T`; `write` moves
        // `value` into the (uninitialised) destination without dropping it.
        unsafe { ptr.as_ptr().cast::<T>().write(value) };
        Self {
            ptr,
            shape: T::SHAPE,
            layout,
        }
    }

    /// Frees the storage *without* running the value's destructor, for when the
    /// value's bytes have already been moved out of it (e.g. bitwise-copied into
    /// a `Partial` by `set_from_peek`), where dropping in place would be a
    /// double-free. On any other path the normal [`Drop`] runs instead.
    pub fn forget_value(self) {
        let this = std::mem::ManuallyDrop::new(self);
        dealloc(this.ptr, this.layout);
    }

    /// Clones the value behind `peek` into a fresh owned allocation. Returns
    /// `None` — leaving the caller to fall back to a record — when the value
    /// cannot be held erased: its shape isn't `Sized`, or has no `Clone` in its
    /// vtable. Only called for a value of a registered type, which is `Send`
    /// (see the module docs).
    pub fn clone_from_peek(peek: Peek<'_, 'static>) -> Option<Self> {
        let shape = peek.shape();
        let ShapeLayout::Sized(layout) = shape.layout else {
            return None;
        };
        let ptr = alloc_for(layout);
        // SAFETY: `ptr` is freshly allocated, uninitialised, and sized/aligned
        // for `shape` (its own layout); `peek` points to a valid value of the
        // same shape. `call_clone_into` returns `None` when the type has no
        // `Clone` vtable, in which case nothing was written — free and bail.
        let cloned =
            unsafe { shape.call_clone_into(peek.data(), PtrMut::new(ptr.as_ptr())) }.is_some();
        if !cloned {
            dealloc(ptr, layout);
            return None;
        }
        Some(Self { ptr, shape, layout })
    }

    /// The shape of the held value.
    pub fn shape(&self) -> &'static Shape {
        self.shape
    }

    /// A [`Peek`] over the held value, for field reads, display and equality.
    pub fn peek(&self) -> Peek<'_, 'static> {
        // SAFETY: `ptr` holds an initialised value of `shape`.
        unsafe { Peek::unchecked_new(PtrConst::new(self.ptr.as_ptr()), self.shape) }
    }

    /// Borrows the held value as `T`, if that is its type.
    pub fn downcast_ref<T: Facet<'static>>(&self) -> Option<&T> {
        // SAFETY: shapes identify types uniquely, so a matching shape means the
        // allocation holds a `T`; `ptr` is valid and aligned for it.
        (self.shape == T::SHAPE).then(|| unsafe { &*(self.ptr.as_ptr() as *const T) })
    }

    /// Mutably borrows the held value as `T`, if that is its type.
    pub fn downcast_mut<T: Facet<'static>>(&mut self) -> Option<&mut T> {
        // SAFETY: as `downcast_ref`, plus `&mut self` gives exclusive access.
        (self.shape == T::SHAPE).then(|| unsafe { &mut *(self.ptr.as_ptr() as *mut T) })
    }
}

impl Drop for ErasedValue {
    fn drop(&mut self) {
        // SAFETY: `ptr` holds an initialised value of `shape` that we own and
        // have not already dropped; after dropping in place the storage is
        // freed with the same layout it was allocated with.
        unsafe {
            self.shape
                .call_drop_in_place(PtrMut::new(self.ptr.as_ptr()));
        }
        dealloc(self.ptr, self.layout);
    }
}

/// Allocates uninitialised, `layout`-sized storage. A zero-sized layout gets a
/// dangling but well-aligned pointer (never passed to the allocator).
fn alloc_for(layout: Layout) -> NonNull<u8> {
    if layout.size() == 0 {
        // A non-null, correctly-aligned dangling pointer for a ZST.
        return NonNull::new(layout.align() as *mut u8).expect("alignment is never zero");
    }
    // SAFETY: `layout` has a non-zero size.
    let ptr = unsafe { std::alloc::alloc(layout) };
    NonNull::new(ptr).unwrap_or_else(|| std::alloc::handle_alloc_error(layout))
}

/// Frees storage from [`alloc_for`]; a no-op for the zero-sized case.
fn dealloc(ptr: NonNull<u8>, layout: Layout) {
    if layout.size() != 0 {
        // SAFETY: `ptr` came from `alloc_for` with this same `layout`.
        unsafe { std::alloc::dealloc(ptr.as_ptr(), layout) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Facet, Clone, PartialEq, Debug)]
    struct Point {
        x: f64,
        label: String,
    }

    #[test]
    fn clones_and_reads_a_value() {
        let point = Point {
            x: 1.5,
            label: "p".into(),
        };
        let erased = ErasedValue::clone_from_peek(Peek::new(&point)).expect("Point is Send+Clone");
        assert_eq!(erased.shape(), Point::SHAPE);
        // Independent clone: borrowing it back yields an equal value.
        assert_eq!(erased.downcast_ref::<Point>(), Some(&point));
        // And a Peek can read a field without the concrete type.
        let field = erased
            .peek()
            .into_struct()
            .unwrap()
            .field_by_name("x")
            .unwrap();
        assert_eq!(field.get::<f64>().copied().ok(), Some(1.5));
    }

    #[test]
    fn downcast_mut_allows_in_place_edits() {
        let point = Point {
            x: 1.0,
            label: "a".into(),
        };
        let mut erased = ErasedValue::clone_from_peek(Peek::new(&point)).unwrap();
        erased.downcast_mut::<Point>().unwrap().x = 9.0;
        assert_eq!(erased.downcast_ref::<Point>().map(|p| p.x), Some(9.0));
        assert!(erased.downcast_mut::<String>().is_none());
    }

    #[test]
    fn downcast_rejects_the_wrong_type() {
        let point = Point {
            x: 0.0,
            label: String::new(),
        };
        let erased = ErasedValue::clone_from_peek(Peek::new(&point)).unwrap();
        assert!(erased.downcast_ref::<String>().is_none());
    }

    #[test]
    fn non_clone_shapes_are_rejected() {
        #[derive(Facet)]
        struct NoClone {
            n: u32,
        }
        let value = NoClone { n: 7 };
        assert!(ErasedValue::clone_from_peek(Peek::new(&value)).is_none());
    }

    #[test]
    fn drop_runs_the_values_destructor() {
        static DROPS: AtomicUsize = AtomicUsize::new(0);

        #[derive(Facet, Clone)]
        struct Tracked {
            _keep: Arc<()>,
        }
        impl Drop for Tracked {
            fn drop(&mut self) {
                DROPS.fetch_add(1, Ordering::SeqCst);
            }
        }

        let tracked = Tracked {
            _keep: Arc::new(()),
        };
        let before = DROPS.load(Ordering::SeqCst);
        let erased = ErasedValue::clone_from_peek(Peek::new(&tracked)).unwrap();
        // The clone is a distinct instance; dropping it runs `Drop` exactly once.
        drop(erased);
        assert_eq!(DROPS.load(Ordering::SeqCst), before + 1);
    }

    #[test]
    fn erased_value_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<ErasedValue>();
    }
}
