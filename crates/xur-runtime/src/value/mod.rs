//! Runtime values.
//!
//! Xur is dynamically checked, so every value carries what it is. Lists and
//! native objects are shared and mutable, like Python's objects; everything
//! else is immutable. Cloning a value is always cheap.
//!
//! Values are `Send + Sync` so threads can share them: shared mutable values
//! are behind a [`Mutex`].

mod equality;
mod foreign_ptr;
mod map_key;
mod native;
mod number;
mod pointer;

use crate::{RunResult, RuntimeError, RuntimeErrorKind};
use std::any::Any;
use std::fmt;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use dashmap::DashMap;

use xur_resolve::{DefId, NativeFnId, RtType};

pub use foreign_ptr::ForeignPtr;
pub use map_key::MapKey;
pub use native::{NativeEnum, NativeObject, Record};
pub use number::{FloatValue, IntValue};
pub use pointer::{Pointee, Pointer};

/// Locks `mutex`. A panic while it was held doesn't stop the program from
/// using the value, as Xur values have no invariants a panic could break.
pub fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Locks two shared values and calls `f` with both. When they are the same
/// value (an aliased `Arc`, as in `xs.zip(xs)`), it is locked once and `f`
/// gets it for both sides. Otherwise the two are locked in the order of their
/// addresses, whichever way round they are passed, so two threads working on
/// the same pair never wait on each other.
pub fn with_pair<T: ?Sized, R>(
    a: &Arc<Mutex<T>>,
    b: &Arc<Mutex<T>>,
    f: impl FnOnce(&T, &T) -> R,
) -> R {
    if Arc::ptr_eq(a, b) {
        let g = lock(a);
        f(&g, &g)
    } else if Arc::as_ptr(a).cast::<()>() < Arc::as_ptr(b).cast::<()>() {
        let ga = lock(a);
        let gb = lock(b);
        f(&ga, &gb)
    } else {
        let gb = lock(b);
        let ga = lock(a);
        f(&ga, &gb)
    }
}

#[derive(Debug, Clone)]
pub enum Value {
    /// `()`, the value of expressions that produce nothing.
    Unit,
    Bool(bool),
    Int(IntValue),
    Float(FloatValue),
    Str(Arc<str>),
    Tuple(Arc<[Value]>),
    /// A list: its items and their type, shared and mutable.
    List(Arc<Mutex<ListData>>),
    /// `#{k: v}`, shared and mutable like a list.
    Map(Arc<DashMap<MapKey, Value>>),
    /// A byte buffer, shared and mutable like a list (Python's `bytearray`).
    Bytes(Arc<Mutex<Vec<u8>>>),
    /// A raw pointer, for memory-level operations.
    Ptr(Pointer),
    /// A pointer into other memory, such as another process's. Scripts use it
    /// as they do any pointer. It is a variant of its own so that code working
    /// with this process's memory can't take it for an address there.
    ForeignPtr(Arc<ForeignPtr>),
    /// An instance of a struct or enum variant defined in Xur.
    Adt(Arc<Adt>),
    /// A value of a registered Rust type, held as the Rust value itself.
    Native(Arc<NativeObject>),
    /// A value of a registered Rust enum type. Keeps the boxed Rust value
    /// (like `Native`) while exposing the active variant and fields so the
    /// VM can pattern-match on it.
    NativeEnum(Arc<NativeEnum>),
    /// A value of an unregistered Rust struct, converted to named fields.
    Record(Arc<Record>),
    /// A function defined in Xur, including those in `impl` blocks.
    Fn(DefId),
    /// The constructor of a tuple struct or tuple variant used as a
    /// function, as in `Some(1)` or `list.map(Some)`.
    Ctor(DefId),
    /// A function implemented in Rust.
    NativeFn(NativeFnId),
    /// A closure: code owned by the engine running it, and what it captured.
    Closure(Arc<Closure>),
    /// An iterator, from iterating a list or range or from a native function.
    Iterator(Arc<ValueIter>),
    /// A module: modules are values.
    Module(DefId),
    /// `a..b`, `a..=b`, `a..`, `..b` over integers. Boxed so the (rarely used,
    /// ~40-byte) range doesn't bloat every `Value` — keeping `Value` small
    /// makes the hot register load/store copies cheaper.
    Range(Box<Range>),
    /// A type used as a value: `u32`, `fn(u32) -> str`, etc.
    Type(Box<RtType>),
}

/// The type of a list's elements.
#[derive(Debug, Clone, PartialEq)]
pub enum ListElem {
    /// Not decided yet. A list built from values (by a literal or a native
    /// function) gets its type from them the first time it's needed: the
    /// type they all share, or `Untyped` if they differ. An empty one takes
    /// the type of the first element added, or of the first written type it
    /// meets.
    Unset,
    /// Holds values of any type: a list whose items differed.
    Untyped,
    /// Holds only values of this type.
    Typed(Arc<RtType>),
}

/// A list's items and their element type. Derefs to the items, for code
/// that reads or reorders them; adding items should go through the VM's
/// checks, so a typed list stays true to its type.
#[derive(Debug, Clone)]
pub struct ListData {
    pub elem: ListElem,
    pub items: Vec<Value>,
}

impl ListData {
    /// `items`, of a type to be decided.
    pub fn new(items: Vec<Value>) -> Self {
        Self {
            elem: ListElem::Unset,
            items,
        }
    }
}

impl std::ops::Deref for ListData {
    type Target = Vec<Value>;
    fn deref(&self) -> &Vec<Value> {
        &self.items
    }
}

impl std::ops::DerefMut for ListData {
    fn deref_mut(&mut self) -> &mut Vec<Value> {
        &mut self.items
    }
}

/// An instance of a struct, or of an enum variant, defined in Xur.
#[derive(Debug, Clone)]
pub struct Adt {
    /// The struct or variant.
    pub ctor: DefId,
    pub fields: Vec<Value>,
}

/// A closure value.
#[derive(Debug)]
pub struct Closure {
    /// The closure's code, in whatever form the engine running it uses.
    pub code: Arc<dyn Any + Send + Sync>,
    /// The values of the variables it captured when it was created.
    /// Wrapped in a Mutex so repeated calls can write back mutations.
    pub captures: Mutex<Vec<Value>>,
    /// The type arguments in effect where it was created.
    pub type_args: Vec<crate::TypeRef>,
}

/// A shared iterator over values.
pub struct ValueIter(IterSource);

/// Where a [`ValueIter`]'s values come from.
enum IterSource {
    /// The integers from `next` up to, not including, `end`. Advancing is
    /// one atomic step, with no lock and no call through a pointer, which
    /// is what a `for` loop over a range does on every round.
    Ints {
        next: AtomicI64,
        end: i64,
    },
    /// The items of a list, read from the list itself one index at a time.
    /// The list must still be `len` items long each time one is read.
    List {
        items: Arc<Mutex<ListData>>,
        next: AtomicUsize,
        len: usize,
    },
    /// The bytes of a byte string, read as the items of a list are.
    Bytes {
        bytes: Arc<Mutex<Vec<u8>>>,
        next: AtomicUsize,
        len: usize,
    },
    Other(Mutex<Box<dyn Iterator<Item = Value> + Send>>),
}

/// The error for a collection that grew or shrank under a loop over it.
#[cold]
fn changed_while_iterated(what: &str) -> RuntimeError {
    RuntimeError::of_kind(
        RuntimeErrorKind::Index,
        format!("{what} changed while it was being iterated"),
    )
}

impl ValueIter {
    pub fn new(iter: impl Iterator<Item = Value> + Send + 'static) -> Self {
        Self(IterSource::Other(Mutex::new(Box::new(iter))))
    }

    /// An iterator over the integers from `start` up to, not including,
    /// `end`.
    pub fn ints(start: i64, end: i64) -> Self {
        Self(IterSource::Ints {
            next: AtomicI64::new(start),
            end,
        })
    }

    /// An iterator over the items of `items` as they are when each is
    /// reached: nothing is copied, an item replaced before the loop gets to
    /// it is seen, and a list that is longer or shorter than it was here
    /// when the next item is asked for makes [`next`](Self::next) fail.
    pub fn list(items: Arc<Mutex<ListData>>) -> Self {
        let len = lock(&items).items.len();
        Self(IterSource::List {
            items,
            next: AtomicUsize::new(0),
            len,
        })
    }

    /// An iterator over the bytes of `bytes`, as [`list`](Self::list) is
    /// over a list's items.
    pub fn bytes(bytes: Arc<Mutex<Vec<u8>>>) -> Self {
        let len = lock(&bytes).len();
        Self(IterSource::Bytes {
            bytes,
            next: AtomicUsize::new(0),
            len,
        })
    }

    /// For an iterator over a range of integers, the next one and the one it
    /// stops before; `None` for any other. The iterator is left where it is,
    /// so whoever goes on counting from there does so in its place.
    ///
    /// ```
    /// use xur_runtime::ValueIter;
    ///
    /// let iter = ValueIter::ints(3, 10);
    /// iter.next().unwrap();
    /// assert_eq!(iter.remaining_ints(), Some((4, 10)));
    /// ```
    pub fn remaining_ints(&self) -> Option<(i64, i64)> {
        match &self.0 {
            IterSource::Ints { next, end } => Some((next.load(Ordering::Relaxed), *end)),
            IterSource::List { .. } | IterSource::Bytes { .. } | IterSource::Other(_) => None,
        }
    }

    /// The next value, `None` at the end. Fails only over a list or a byte
    /// string whose length changed since the iterator was made.
    #[allow(clippy::should_implement_trait)] // it is shared, so `&self`
    #[inline]
    pub fn next(&self) -> RunResult<Option<Value>> {
        Ok(match &self.0 {
            IterSource::List { items, next, len } => {
                let items = lock(items);
                if items.items.len() != *len {
                    return Err(changed_while_iterated("the list"));
                }
                // A list is never `usize::MAX` items long, so a finished
                // iterator asked again does not wrap round to its start.
                let index = next.fetch_add(1, Ordering::Relaxed);
                items.items.get(index).cloned()
            }
            IterSource::Bytes { bytes, next, len } => {
                let bytes = lock(bytes);
                if bytes.len() != *len {
                    return Err(changed_while_iterated("the byte string"));
                }
                let index = next.fetch_add(1, Ordering::Relaxed);
                bytes.get(index).map(|byte| Value::Int((*byte).into()))
            }
            other => return Ok(other.next_infallible()),
        })
    }
}

impl IterSource {
    /// The next value of a source that cannot fail.
    #[inline]
    fn next_infallible(&self) -> Option<Value> {
        match self {
            IterSource::List { .. } | IterSource::Bytes { .. } => {
                unreachable!("read by `ValueIter::next`")
            }
            IterSource::Ints { next, end } => {
                let mut current = next.load(Ordering::Relaxed);
                loop {
                    if current >= *end {
                        return None;
                    }
                    match next.compare_exchange_weak(
                        current,
                        current + 1,
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    ) {
                        Ok(_) => return Some(Value::int(current)),
                        Err(actual) => current = actual,
                    }
                }
            }
            IterSource::Other(iter) => lock(iter).next(),
        }
    }
}

impl fmt::Debug for ValueIter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ValueIter")
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    pub start: Option<i64>,
    pub end: Option<i64>,
    /// Whether `end` is included, as in `a..=b`.
    pub inclusive: bool,
}

impl Value {
    /// The pointer to `address`, with nothing known of what is there.
    pub fn ptr(address: u64) -> Self {
        Self::Ptr(Pointer::untyped(address))
    }

    /// The address and what is there, for a pointer into any memory.
    pub fn as_pointer(&self) -> Option<Pointer> {
        match self {
            Self::Ptr(pointer) => Some(*pointer),
            Self::ForeignPtr(foreign) => Some(foreign.pointer),
            _ => None,
        }
    }

    /// `pointer`, in the memory this pointer is into: this process's unless
    /// it is a [`ForeignPtr`].
    pub fn with_pointer(&self, pointer: Pointer) -> Self {
        match self {
            Self::ForeignPtr(foreign) => Self::ForeignPtr(foreign.with_pointer(pointer).into()),
            _ => Self::Ptr(pointer),
        }
    }

    /// Convenience: `Value::int(42)` creates `Value::Int(IntValue::I64(42))`.
    pub fn int(v: i64) -> Self {
        Self::Int(IntValue::I64(v))
    }

    /// An integer literal: untyped until it meets a typed integer or a type
    /// check (see [`IntValue::Untyped`]).
    pub fn untyped_int(v: i64) -> Self {
        Self::Int(IntValue::Untyped(v))
    }

    pub fn float(v: f64) -> Self {
        Self::Float(FloatValue::F64(v))
    }

    /// A string value, allocating a new backing store from `s`.
    pub fn str(s: &str) -> Self {
        Self::Str(s.into())
    }

    /// A string value sharing an existing `Arc<str>` (no realloc) — so sites
    /// that already hold the shared string funnel through here rather than
    /// naming the `Str` representation directly.
    pub fn str_shared(s: Arc<str>) -> Self {
        Self::Str(s)
    }

    /// A list of `items`, whose element type is decided from them when it's
    /// first needed (see [`ListElem::Unset`]).
    pub fn list(items: Vec<Value>) -> Self {
        Self::List(Arc::new(Mutex::new(ListData::new(items))))
    }

    /// A list of `items` whose element type is already known.
    pub fn list_with(elem: ListElem, items: Vec<Value>) -> Self {
        Self::List(Arc::new(Mutex::new(ListData { elem, items })))
    }

    /// A list that shares an existing backing store (e.g. aliasing another list
    /// value), rather than wrapping a fresh `Vec`.
    pub fn list_shared(list: Arc<Mutex<ListData>>) -> Self {
        Self::List(list)
    }

    /// A map of `entries`, or an error if a key can't be a map key.
    pub fn map(entries: Vec<(Value, Value)>) -> Result<Self, RuntimeError> {
        let map = DashMap::new();
        for (k, v) in entries {
            map.insert(MapKey::new(k)?, v);
        }
        Ok(Self::Map(Arc::new(map)))
    }

    pub fn bytes(bytes: Vec<u8>) -> Self {
        Self::Bytes(Arc::new(Mutex::new(bytes)))
    }

    pub fn tuple(items: Vec<Value>) -> Self {
        if items.is_empty() {
            Self::Unit
        } else {
            Self::Tuple(items.into())
        }
    }

    pub fn adt(ctor: DefId, fields: Vec<Value>) -> Self {
        Self::Adt(Arc::new(Adt { ctor, fields }))
    }

    /// A byte buffer sharing an existing backing store (cf. [`Value::bytes`]).
    pub fn bytes_shared(bytes: Arc<Mutex<Vec<u8>>>) -> Self {
        Self::Bytes(bytes)
    }

    /// A tuple sharing an existing backing store. Like [`Value::tuple`], an
    /// empty one is `()`.
    pub fn tuple_shared(items: Arc<[Value]>) -> Self {
        if items.is_empty() {
            Self::Unit
        } else {
            Self::Tuple(items)
        }
    }

    /// A map sharing an existing backing store (cf. [`Value::map`]).
    pub fn map_shared(entries: Arc<DashMap<MapKey, Value>>) -> Self {
        Self::Map(entries)
    }

    /// An ADT value from an already-built `Adt` (shared or freshly boxed here).
    pub fn adt_of(adt: impl Into<Arc<Adt>>) -> Self {
        Self::Adt(adt.into())
    }

    /// A record value from a `Record` (boxed here) or an existing `Arc<Record>`.
    pub fn record(record: impl Into<Arc<Record>>) -> Self {
        Self::Record(record.into())
    }

    /// A native (registered Rust) object.
    pub fn native(object: impl Into<Arc<NativeObject>>) -> Self {
        Self::Native(object.into())
    }

    /// A native (registered Rust) enum value.
    pub fn native_enum(value: impl Into<Arc<NativeEnum>>) -> Self {
        Self::NativeEnum(value.into())
    }

    /// A closure value.
    pub fn closure(closure: impl Into<Arc<Closure>>) -> Self {
        Self::Closure(closure.into())
    }

    /// An iterator value.
    pub fn iterator(iter: impl Into<Arc<ValueIter>>) -> Self {
        Self::Iterator(iter.into())
    }

    /// A range value (boxed to keep `Value` small).
    pub fn range(range: Range) -> Self {
        Self::Range(Box::new(range))
    }

    /// A type-as-value (boxed to keep `Value` small).
    pub fn ty(ty: RtType) -> Self {
        Self::Type(Box::new(ty))
    }

    /// How the kind of value is named in error messages.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Unit => "unit",
            Self::Bool(_) => "bool",
            Self::Int(_) => "integer",
            Self::Float(_) => "float",
            Self::Str(_) => "string",
            Self::Tuple(_) => "tuple",
            Self::List(_) => "list",
            Self::Map(_) => "map",
            Self::Bytes(_) => "bytes",
            Self::Ptr(_) => "pointer",
            Self::ForeignPtr(_) => "pointer into other memory",
            Self::Adt(_) => "struct or enum",
            Self::Native(_) => "native object",
            Self::NativeEnum(_) => "native enum",
            Self::Record(_) => "record",
            Self::Fn(_) | Self::NativeFn(_) => "function",
            Self::Closure(_) => "closure",
            Self::Iterator(_) => "iterator",
            Self::Ctor(_) => "constructor",
            Self::Module(_) => "module",
            Self::Range(_) => "range",
            Self::Type(_) => "type",
        }
    }

    /// Whether this value can be invoked as a callback: a function, closure,
    /// constructor, or native function.
    pub fn is_callable(&self) -> bool {
        matches!(
            self,
            Self::Fn(_) | Self::Ctor(_) | Self::NativeFn(_) | Self::Closure(_)
        )
    }
}

/// The kinds of built-in value that have methods, like `list.push(x)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuiltinType {
    Bool,
    Int,
    Float,
    Str,
    Tuple,
    List,
    Map,
    Bytes,
    Ptr,
    Range,
    Record,
    /// Every struct and enum variant defined in Xur, for methods they all
    /// have, like `to_bytes`. Their own `impl` functions come first.
    Struct,
}

impl fmt::Display for BuiltinType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Bool => "bool",
            Self::Int => "int",
            Self::Float => "float",
            Self::Str => "str",
            Self::Tuple => "tuple",
            Self::List => "list",
            Self::Map => "map",
            Self::Bytes => "bytes",
            Self::Ptr => "ptr",
            Self::Range => "range",
            Self::Record => "record",
            Self::Struct => "struct",
        })
    }
}

impl Value {
    /// The built-in type whose methods `value.method()` looks up.
    pub fn builtin_type(&self) -> Option<BuiltinType> {
        Some(match self {
            Self::Bool(_) => BuiltinType::Bool,
            Self::Int(_) => BuiltinType::Int,
            Self::Float(_) => BuiltinType::Float,
            Self::Str(_) => BuiltinType::Str,
            Self::Tuple(_) => BuiltinType::Tuple,
            Self::List(_) => BuiltinType::List,
            Self::Map(_) => BuiltinType::Map,
            Self::Bytes(_) => BuiltinType::Bytes,
            Self::Ptr(_) | Self::ForeignPtr(_) => BuiltinType::Ptr,
            Self::Range(_) => BuiltinType::Range,
            Self::Record(_) => BuiltinType::Record,
            Self::Adt(_) => BuiltinType::Struct,
            // Native values have the methods registered for their type,
            // and the rest have none.
            Self::Unit
            | Self::Native(_)
            | Self::NativeEnum(_)
            | Self::Fn(_)
            | Self::Ctor(_)
            | Self::NativeFn(_)
            | Self::Closure(_)
            | Self::Iterator(_)
            | Self::Module(_)
            | Self::Type(_) => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xur_resolve::IntKind;

    #[test]
    fn only_hashable_values_are_map_keys() {
        assert!(MapKey::new(Value::int(1)).is_ok());
        assert!(MapKey::new(Value::str("a")).is_ok());
        assert!(MapKey::new(Value::float(1.5)).is_err());
        assert!(MapKey::new(Value::list(vec![])).is_err());
        assert!(Value::map(vec![(Value::float(1.0), Value::Unit)]).is_err());
    }

    #[test]
    fn values_can_be_shared_between_threads() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Value>();
    }

    #[test]
    fn equality_is_structural_and_kind_strict() {
        assert_eq!(
            Value::list(vec![Value::int(1)]),
            Value::list(vec![Value::int(1)])
        );
        assert_ne!(Value::int(1), Value::float(1.0));
        assert_eq!(Value::str("a"), Value::str("a"));
        assert_eq!(Value::tuple(vec![]), Value::Unit);
        assert_eq!(Value::tuple_shared(Arc::from(Vec::new())), Value::Unit);
    }

    #[test]
    fn usize_and_isize_report_their_own_type() {
        // Pointer-width ints carry their own kind, distinct from u64/i64.
        assert_eq!(IntValue::from(5usize).kind(), IntKind::Usize);
        assert_eq!(IntValue::from(-3isize).kind(), IntKind::Isize);
    }

    #[test]
    fn as_type_retags_in_range_and_rejects_out_of_range() {
        // `matches!`, not `==`: IntValue equality compares by value, so it must
        // be the right variant, not merely the right magnitude.
        assert!(matches!(
            IntValue::as_type(5, IntKind::Usize),
            Some(IntValue::Usize(5))
        ));
        assert!(matches!(
            IntValue::as_type(200, IntKind::U8),
            Some(IntValue::U8(200))
        ));
        assert!(matches!(
            IntValue::as_type(-3, IntKind::Isize),
            Some(IntValue::Isize(-3))
        ));
        assert_eq!(IntValue::as_type(300, IntKind::U8), None); // out of range
        assert_eq!(IntValue::as_type(-1, IntKind::U8), None); // out of range
    }

    #[test]
    fn int_value_cross_width_equality() {
        assert_eq!(IntValue::I64(42), IntValue::U8(42));
        assert_eq!(IntValue::U32(0), IntValue::I8(0));
        assert_ne!(IntValue::I64(-1), IntValue::U64(u64::MAX));
    }

    #[test]
    fn int_value_ordering() {
        assert!(IntValue::I64(-1) < IntValue::U8(0));
        assert!(IntValue::U64(u64::MAX) > IntValue::I64(i64::MAX));
    }

    #[test]
    fn int_value_conversions() {
        assert_eq!(IntValue::U64(u64::MAX).to_i64(), None);
        assert_eq!(IntValue::U64(42).to_i64(), Some(42));
        assert_eq!(IntValue::I64(-1).to_u64(), None);
        assert_eq!(IntValue::U8(255).to_u64(), Some(255));
    }

    #[test]
    fn float_value_cross_width_equality() {
        assert_eq!(FloatValue::F32(1.0), FloatValue::F64(1.0));
    }

    #[test]
    fn value_stays_small() {
        // `Value` is copied on every register load/store in the VM, so it must
        // stay compact. `Range` is boxed (rather than inlined) specifically to
        // keep a rarely-used ~40-byte variant from bloating every `Value`.
        assert!(
            size_of::<Value>() <= 24,
            "Value grew to {} bytes — did a large variant get inlined?",
            size_of::<Value>()
        );
    }
}
