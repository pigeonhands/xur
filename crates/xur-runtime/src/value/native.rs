//! Values that come from Rust: native objects, native enums and records.

use std::any::Any;
use std::fmt;
use std::sync::{Arc, Mutex};

use facet::{Facet, Peek};
use xur_resolve::NativeTypeId;
use xur_span::Symbol;

use super::{BuiltinType, Value, lock};
use crate::erased::ErasedValue;

/// A value of a registered Rust type. Methods registered as taking
/// `&mut self` change it in place, and every Xur value referring to it sees
/// the change.
///
/// The Rust value is held type-erased, as an [`ErasedValue`] keyed by its
/// facet shape, so the opaque path (`ty::<T>`, which knows the concrete `T`)
/// and the reflected path (the walk, which has only a `&Shape`) store and read
/// their values through exactly the same code.
pub struct NativeObject {
    pub ty: NativeTypeId,
    value: Mutex<ErasedValue>,
    /// Memory the Rust value borrows, kept alive for as long as the object:
    /// the file bytes behind a parsed `PEFile<'static>`, for instance. The
    /// value's `'static` references stay valid because this never moves or
    /// drops while the value does.
    _keep_alive: Option<Arc<dyn Any + Send + Sync>>,
    /// Concrete type arguments for generic native types, e.g.
    /// `[BuiltinType::Bool]` for a `Cell<bool>`.
    type_args: Vec<BuiltinType>,
}

impl NativeObject {
    /// A native object holding `value`, whose concrete type is known here.
    pub fn new<T: Facet<'static> + Send + 'static>(ty: NativeTypeId, value: T) -> Self {
        Self {
            ty,
            value: Mutex::new(ErasedValue::from_value(value)),
            _keep_alive: None,
            type_args: Vec::new(),
        }
    }

    /// A native object holding an already type-erased value, whose Rust type
    /// is known only by its shape (as discovered by the reflection walk).
    pub fn erased(ty: NativeTypeId, value: ErasedValue) -> Self {
        Self {
            ty,
            value: Mutex::new(value),
            _keep_alive: None,
            type_args: Vec::new(),
        }
    }

    /// A native object with concrete type arguments for a generic type.
    pub fn with_type_args<T: Facet<'static> + Send + 'static>(
        ty: NativeTypeId,
        value: T,
        type_args: Vec<BuiltinType>,
    ) -> Self {
        Self {
            ty,
            value: Mutex::new(ErasedValue::from_value(value)),
            _keep_alive: None,
            type_args,
        }
    }

    /// A native object whose value borrows `keep_alive`, which is held as
    /// long as the object so those borrows stay valid.
    pub fn borrowing<T: Facet<'static> + Send + 'static>(
        ty: NativeTypeId,
        value: T,
        keep_alive: Arc<dyn Any + Send + Sync>,
    ) -> Self {
        Self {
            ty,
            value: Mutex::new(ErasedValue::from_value(value)),
            _keep_alive: Some(keep_alive),
            type_args: Vec::new(),
        }
    }

    /// Calls `f` with the Rust value, if it is a `T`.
    pub fn with<T: Facet<'static>, R>(&self, f: impl FnOnce(&T) -> R) -> Option<R> {
        lock(&self.value).downcast_ref::<T>().map(f)
    }

    /// Calls `f` with the Rust value mutably, if it is a `T`.
    pub fn with_mut<T: Facet<'static>, R>(&self, f: impl FnOnce(&mut T) -> R) -> Option<R> {
        lock(&self.value).downcast_mut::<T>().map(f)
    }

    /// The concrete type arguments of this object, e.g. `[Bool]` for
    /// `Cell<bool>`. Empty for non-generic types.
    pub fn type_args(&self) -> &[BuiltinType] {
        &self.type_args
    }

    /// The memory this object keeps alive for its value's borrows, to share
    /// with a part of it parsed from the same bytes.
    pub fn keep_alive(&self) -> Option<Arc<dyn Any + Send + Sync>> {
        self._keep_alive.clone()
    }

    /// Calls `f` with a [`Peek`] over the Rust value: shape-driven field
    /// reads, display and equality, needing no concrete type.
    pub fn with_peek<R>(&self, f: impl FnOnce(Peek<'_, 'static>) -> R) -> R {
        f(lock(&self.value).peek())
    }

    /// Calls `f` with a [`Peek`] over each of two different objects' values.
    /// The objects are locked in the order of their addresses, whichever way
    /// round they are passed, so two threads working on the same pair never
    /// wait on each other.
    pub(crate) fn with_peek_pair<R>(
        left: &Self,
        right: &Self,
        f: impl FnOnce(Peek<'_, 'static>, Peek<'_, 'static>) -> R,
    ) -> R {
        debug_assert!(
            !std::ptr::eq(left, right),
            "one object can't be locked twice"
        );
        let (left_value, right_value) = if std::ptr::from_ref(left) < std::ptr::from_ref(right) {
            let left_value = lock(&left.value);
            (left_value, lock(&right.value))
        } else {
            let right_value = lock(&right.value);
            (lock(&left.value), right_value)
        };
        f(left_value.peek(), right_value.peek())
    }
}

impl fmt::Debug for NativeObject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("NativeObject").field(&self.ty).finish()
    }
}

/// A value of a registered Rust enum type. Keeps the boxed Rust value for
/// method dispatch and `from_value`, while exposing the active variant and
/// its fields so the VM can pattern-match on it.
pub struct NativeEnum {
    pub object: Arc<NativeObject>,
    pub variant: Symbol,
    pub fields: Vec<(Symbol, Value)>,
}

impl NativeEnum {
    pub fn field(&self, name: Symbol) -> Option<&Value> {
        self.fields
            .iter()
            .find(|(field, _)| *field == name)
            .map(|(_, value)| value)
    }
}

impl fmt::Debug for NativeEnum {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeEnum")
            .field("ty", &self.object.ty)
            .field("variant", &self.variant)
            .finish()
    }
}

impl PartialEq for NativeEnum {
    fn eq(&self, other: &Self) -> bool {
        self.object.ty == other.object.ty
            && self.variant == other.variant
            && self.fields == other.fields
    }
}

/// Named fields: a value of a Rust struct or enum converted to Xur, or a
/// record read with a layout.
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    /// The concrete native type this record is an instance of, if any. The
    /// record layout carries two kinds of value: with `ty: Some(id)` the record
    /// **is** that named type — the fallback representation of a reflected type
    /// (registered via `reflect_type`) whose shape isn't `Clone`, so it could
    /// not be held as a live native value; it still checks nominally as
    /// `RtType::Native { id }` and displays with its name. With `ty: None` it is
    /// the untyped `record` primitive (`PrimTy::Record`), a bag of fields of no
    /// particular type. So "record" is the representation, not necessarily the
    /// type.
    pub ty: Option<NativeTypeId>,
    /// For a value of a Rust enum, its variant, e.g. `Amd64`.
    pub variant: Option<Symbol>,
    pub fields: Vec<(Symbol, Value)>,
}

impl Record {
    /// A record of no particular type.
    pub fn new(fields: Vec<(Symbol, Value)>) -> Self {
        Self {
            ty: None,
            variant: None,
            fields,
        }
    }

    pub fn field(&self, name: Symbol) -> Option<&Value> {
        self.fields
            .iter()
            .find(|(field, _)| *field == name)
            .map(|(_, value)| value)
    }
}
