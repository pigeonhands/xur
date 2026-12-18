//! Runtime values.
//!
//! Xur is dynamically checked, so every value carries what it is. Lists and
//! native objects are shared and mutable, like Python's objects; everything
//! else is immutable. Cloning a value is always cheap.
//!
//! Values are `Send + Sync` so threads can share them: shared mutable values
//! are behind a [`Mutex`].

use crate::RuntimeError;
use crate::erased::ErasedValue;
use std::any::Any;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use dashmap::DashMap;
use facet::{Facet, Peek};

use xur_resolve::{DefId, FloatKind, IntKind, NativeFnId, NativeTypeId, RtType};
use xur_span::Symbol;

/// Locks `mutex`. A panic while it was held doesn't stop the program from
/// using the value, as Xur values have no invariants a panic could break.
pub fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Locks two shared values for reading without cloning. When they are the same
/// value (aliased `Arc` — e.g. `xs.zip(xs)`), locks it once and hands the single
/// guard to both sides; otherwise locks each. This avoids the deadlock a plain
/// double `lock` of the same non-reentrant `Mutex` would hit.
pub fn with_pair<T: ?Sized, R>(
    a: &Arc<Mutex<T>>,
    b: &Arc<Mutex<T>>,
    f: impl FnOnce(&T, &T) -> R,
) -> R {
    if Arc::ptr_eq(a, b) {
        let g = lock(a);
        f(&g, &g)
    } else {
        let ga = lock(a);
        let gb = lock(b);
        f(&ga, &gb)
    }
}

/// An integer value that preserves its original width.
#[derive(Debug, Clone, Copy)]
pub enum IntValue {
    I8(i8),
    I16(i16),
    I32(i32),
    I64(i64),
    U8(u8),
    U16(u16),
    U32(u32),
    U64(u64),
    Usize(usize),
    Isize(isize),
    /// An integer literal that hasn't met a typed integer or a type check
    /// yet. It takes the type of the first one it meets (`x * 2` with a u8
    /// `x` is u8 arithmetic) and otherwise reads as an `i64`.
    Untyped(i64),
}

impl IntValue {
    pub fn to_i128(self) -> i128 {
        match self {
            Self::I8(v) => v as i128,
            Self::I16(v) => v as i128,
            Self::I32(v) => v as i128,
            Self::I64(v) => v as i128,
            Self::U8(v) => v as i128,
            Self::U16(v) => v as i128,
            Self::U32(v) => v as i128,
            Self::U64(v) => v as i128,
            Self::Usize(v) => v as i128,
            Self::Isize(v) => v as i128,
            Self::Untyped(v) => v as i128,
        }
    }

    pub fn to_i64(self) -> Option<i64> {
        i64::try_from(self.to_i128()).ok()
    }

    pub fn to_u64(self) -> Option<u64> {
        u64::try_from(self.to_i128()).ok()
    }

    pub fn to_u32(self) -> Option<u32> {
        u32::try_from(self.to_i128()).ok()
    }

    pub fn to_usize(self) -> Option<usize> {
        usize::try_from(self.to_i128()).ok()
    }

    pub fn as_f64(self) -> f64 {
        self.to_i128() as f64
    }

    pub fn is_signed(self) -> bool {
        matches!(
            self,
            Self::I8(_)
                | Self::I16(_)
                | Self::I32(_)
                | Self::I64(_)
                | Self::Isize(_)
                | Self::Untyped(_)
        )
    }

    pub fn is_zero(self) -> bool {
        self.to_i128() == 0
    }

    pub fn width(self) -> u8 {
        match self {
            Self::I8(_) | Self::U8(_) => 1,
            Self::I16(_) | Self::U16(_) => 2,
            Self::I32(_) | Self::U32(_) => 4,
            Self::I64(_) | Self::U64(_) | Self::Usize(_) | Self::Isize(_) | Self::Untyped(_) => 8,
        }
    }

    /// The promoted `(signed, width)` of a binary op: signed if either operand
    /// is, width the wider of the two. The single rule for arithmetic and
    /// bitwise, so they agree.
    pub fn promote_type(a: Self, b: Self) -> (bool, u8) {
        (a.is_signed() || b.is_signed(), a.width().max(b.width()))
    }

    /// Wrap `value` into `(signed, width)` (two's-complement), as Rust's
    /// release-mode / `wrapping_*` arithmetic does.
    pub fn wrap(value: i128, signed: bool, width: u8) -> Self {
        match (signed, width) {
            (true, 1) => Self::I8(value as i8),
            (true, 2) => Self::I16(value as i16),
            (true, 4) => Self::I32(value as i32),
            (true, _) => Self::I64(value as i64),
            (false, 1) => Self::U8(value as u8),
            (false, 2) => Self::U16(value as u16),
            (false, 4) => Self::U32(value as u32),
            (false, _) => Self::U64(value as u64),
        }
    }

    /// Negation, preserving width and wrapping on overflow. The result is signed
    /// (negating a value yields a signed value).
    /// An untyped literal stays untyped (`-5` is a literal too).
    pub fn wrapping_neg(self) -> Self {
        match self {
            Self::Untyped(v) => Self::Untyped(v.wrapping_neg()),
            typed => Self::wrap(typed.to_i128().wrapping_neg(), true, typed.width()),
        }
    }

    /// This value's integer kind (its width and signedness as one enum).
    pub fn kind(self) -> IntKind {
        match self {
            Self::I8(_) => IntKind::I8,
            Self::I16(_) => IntKind::I16,
            Self::I32(_) => IntKind::I32,
            Self::I64(_) => IntKind::I64,
            Self::U8(_) => IntKind::U8,
            Self::U16(_) => IntKind::U16,
            Self::U32(_) => IntKind::U32,
            Self::U64(_) => IntKind::U64,
            Self::Usize(_) => IntKind::Usize,
            Self::Isize(_) => IntKind::Isize,
            // Read as an i64 wherever a width is asked for.
            Self::Untyped(_) => IntKind::I64,
        }
    }

    /// Whether this is an untyped literal (see [`IntValue::Untyped`]).
    pub fn is_untyped(self) -> bool {
        matches!(self, Self::Untyped(_))
    }

    /// An untyped literal given the type `kind`, or `None` if it doesn't fit;
    /// a typed value is returned unchanged.
    pub fn adopt(self, kind: IntKind) -> Option<Self> {
        match self {
            Self::Untyped(v) => Self::as_type(i128::from(v), kind),
            typed => Some(typed),
        }
    }

    /// This value's type, preserving width and signedness.
    pub fn rt_type(self) -> RtType {
        RtType::from(self.kind())
    }

    pub fn bit_not(self) -> Self {
        match self {
            Self::I8(v) => Self::I8(!v),
            Self::I16(v) => Self::I16(!v),
            Self::I32(v) => Self::I32(!v),
            Self::I64(v) => Self::I64(!v),
            Self::U8(v) => Self::U8(!v),
            Self::U16(v) => Self::U16(!v),
            Self::U32(v) => Self::U32(!v),
            Self::U64(v) => Self::U64(!v),
            Self::Usize(v) => Self::Usize(!v),
            Self::Isize(v) => Self::Isize(!v),
            Self::Untyped(v) => Self::Untyped(!v),
        }
    }

    /// Reinterpret `value` as the integer type `kind`, returning `None` if
    /// `value` is out of that type's range. The reverse of [`kind`](Self::kind).
    pub fn as_type(value: i128, kind: IntKind) -> Option<Self> {
        Some(match kind {
            IntKind::I8 => Self::I8(i8::try_from(value).ok()?),
            IntKind::I16 => Self::I16(i16::try_from(value).ok()?),
            IntKind::I32 => Self::I32(i32::try_from(value).ok()?),
            IntKind::I64 => Self::I64(i64::try_from(value).ok()?),
            IntKind::Isize => Self::Isize(isize::try_from(value).ok()?),
            IntKind::U8 => Self::U8(u8::try_from(value).ok()?),
            IntKind::U16 => Self::U16(u16::try_from(value).ok()?),
            IntKind::U32 => Self::U32(u32::try_from(value).ok()?),
            IntKind::U64 => Self::U64(u64::try_from(value).ok()?),
            IntKind::Usize => Self::Usize(usize::try_from(value).ok()?),
        })
    }
}

impl PartialEq for IntValue {
    fn eq(&self, other: &Self) -> bool {
        self.to_i128() == other.to_i128()
    }
}

impl Eq for IntValue {}

impl PartialOrd for IntValue {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for IntValue {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.to_i128().cmp(&other.to_i128())
    }
}

impl Hash for IntValue {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.to_i128().hash(state);
    }
}

impl fmt::Display for IntValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::I8(v) => write!(f, "{v}"),
            Self::I16(v) => write!(f, "{v}"),
            Self::I32(v) => write!(f, "{v}"),
            Self::I64(v) => write!(f, "{v}"),
            Self::U8(v) => write!(f, "{v}"),
            Self::U16(v) => write!(f, "{v}"),
            Self::U32(v) => write!(f, "{v}"),
            Self::U64(v) => write!(f, "{v}"),
            Self::Usize(v) => write!(f, "{v}"),
            Self::Isize(v) => write!(f, "{v}"),
            Self::Untyped(v) => write!(f, "{v}"),
        }
    }
}

impl From<i8> for IntValue {
    fn from(v: i8) -> Self {
        Self::I8(v)
    }
}
impl From<i16> for IntValue {
    fn from(v: i16) -> Self {
        Self::I16(v)
    }
}
impl From<i32> for IntValue {
    fn from(v: i32) -> Self {
        Self::I32(v)
    }
}
impl From<i64> for IntValue {
    fn from(v: i64) -> Self {
        Self::I64(v)
    }
}
impl From<u8> for IntValue {
    fn from(v: u8) -> Self {
        Self::U8(v)
    }
}
impl From<u16> for IntValue {
    fn from(v: u16) -> Self {
        Self::U16(v)
    }
}
impl From<u32> for IntValue {
    fn from(v: u32) -> Self {
        Self::U32(v)
    }
}
impl From<u64> for IntValue {
    fn from(v: u64) -> Self {
        Self::U64(v)
    }
}
impl From<usize> for IntValue {
    fn from(v: usize) -> Self {
        Self::Usize(v)
    }
}
impl From<isize> for IntValue {
    fn from(v: isize) -> Self {
        Self::Isize(v)
    }
}
impl From<bool> for IntValue {
    fn from(v: bool) -> Self {
        Self::U8(v as u8)
    }
}

/// A float value that preserves its original width.
#[derive(Debug, Clone, Copy)]
pub enum FloatValue {
    F32(f32),
    F64(f64),
}

impl FloatValue {
    pub fn as_f64(self) -> f64 {
        match self {
            Self::F32(v) => v as f64,
            Self::F64(v) => v,
        }
    }

    pub fn as_f32(self) -> f32 {
        match self {
            Self::F32(v) => v,
            Self::F64(v) => v as f32,
        }
    }

    /// Negation, preserving width.
    pub fn negate(self) -> Self {
        match self {
            Self::F32(v) => Self::F32(-v),
            Self::F64(v) => Self::F64(-v),
        }
    }

    pub fn width(self) -> u8 {
        match self {
            Self::F32(_) => 4,
            Self::F64(_) => 8,
        }
    }

    /// This value's type, preserving width.
    pub fn rt_type(self) -> RtType {
        RtType::from(match self {
            Self::F32(_) => FloatKind::F32,
            Self::F64(_) => FloatKind::F64,
        })
    }
}

impl PartialEq for FloatValue {
    fn eq(&self, other: &Self) -> bool {
        self.as_f64() == other.as_f64()
    }
}

impl fmt::Display for FloatValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::F32(v) => write!(f, "{v}"),
            Self::F64(v) => write!(f, "{v}"),
        }
    }
}

impl From<f32> for FloatValue {
    fn from(v: f32) -> Self {
        Self::F32(v)
    }
}
impl From<f64> for FloatValue {
    fn from(v: f64) -> Self {
        Self::F64(v)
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
    /// A raw pointer (address), for memory-level operations.
    Ptr(u64),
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
pub struct ValueIter(Mutex<Box<dyn Iterator<Item = Value> + Send>>);

impl ValueIter {
    pub fn new(iter: impl Iterator<Item = Value> + Send + 'static) -> Self {
        Self(Mutex::new(Box::new(iter)))
    }

    #[allow(clippy::should_implement_trait)] // it is shared, so `&self`
    pub fn next(&self) -> Option<Value> {
        lock(&self.0).next()
    }
}

impl fmt::Debug for ValueIter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ValueIter")
    }
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    pub start: Option<i64>,
    pub end: Option<i64>,
    /// Whether `end` is included, as in `a..=b`.
    pub inclusive: bool,
}

impl Value {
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

    /// A tuple sharing an existing backing store (cf. [`Value::tuple`], which
    /// takes a `Vec` and collapses the empty case to `Unit`).
    pub fn tuple_shared(items: Arc<[Value]>) -> Self {
        Self::Tuple(items)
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
            Self::Ptr(_) => BuiltinType::Ptr,
            Self::Range(_) => BuiltinType::Range,
            Self::Record(_) => BuiltinType::Record,
            Self::Adt(_) => BuiltinType::Struct,
            _ => return None,
        })
    }
}

/// Structural equality, as `==` sees it. Values of different kinds are
/// never equal; in particular `1 == 1.0` is false.
impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Unit, Self::Unit) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::Float(a), Self::Float(b)) => a == b,
            (Self::Str(a), Self::Str(b)) => a == b,
            (Self::Tuple(a), Self::Tuple(b)) => a == b,
            (Self::List(a), Self::List(b)) => Arc::ptr_eq(a, b) || lock(a).items == lock(b).items,
            (Self::Map(a), Self::Map(b)) => {
                Arc::ptr_eq(a, b)
                    || (a.len() == b.len()
                        && a.iter().all(|entry| {
                            b.get(entry.key())
                                .is_some_and(|v| *v.value() == *entry.value())
                        }))
            }
            (Self::Bytes(a), Self::Bytes(b)) => Arc::ptr_eq(a, b) || *lock(a) == *lock(b),
            (Self::Ptr(a), Self::Ptr(b)) => a == b,
            (Self::Adt(a), Self::Adt(b)) => a.ctor == b.ctor && a.fields == b.fields,
            // Native objects are compared by identity here; the interpreter
            // compares their Rust values when the type supports it.
            (Self::Native(a), Self::Native(b)) => Arc::ptr_eq(a, b),
            (Self::NativeEnum(a), Self::NativeEnum(b)) => a == b,
            (Self::Record(a), Self::Record(b)) => a == b,
            (Self::Fn(a), Self::Fn(b)) | (Self::Ctor(a), Self::Ctor(b)) => a == b,
            (Self::Module(a), Self::Module(b)) => a == b,
            (Self::NativeFn(a), Self::NativeFn(b)) => a == b,
            (Self::Range(a), Self::Range(b)) => a == b,
            (Self::Type(a), Self::Type(b)) => a == b,
            (Self::Closure(a), Self::Closure(b)) => Arc::ptr_eq(a, b),
            (Self::Iterator(a), Self::Iterator(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

/// A value used as a map key: a str, int, bool, `()` or a unit enum variant.
/// Build one with [`MapKey::new`], which refuses anything else.
#[derive(Debug, Clone)]
pub struct MapKey(pub Value);

impl MapKey {
    /// `value` as a key, or an error for a value that can't be one (a float,
    /// list, map, ...).
    pub fn new(value: Value) -> Result<Self, RuntimeError> {
        if Self::hashable(&value) {
            Ok(Self(value))
        } else {
            Err(RuntimeError::new(format!(
                "a {} can't be a map key (use a str, int, bool or unit enum variant)",
                value.kind()
            )))
        }
    }

    fn hashable(value: &Value) -> bool {
        match value {
            Value::Unit | Value::Bool(_) | Value::Int(_) | Value::Str(_) => true,
            Value::Adt(adt) => adt.fields.is_empty(),
            _ => false,
        }
    }
}

impl PartialEq for MapKey {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for MapKey {}

impl Hash for MapKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(&self.0).hash(state);
        match &self.0 {
            Value::Unit => {}
            Value::Bool(b) => b.hash(state),
            Value::Int(i) => i.hash(state),
            Value::Str(s) => s.hash(state),
            Value::Adt(adt) if adt.fields.is_empty() => adt.ctor.hash(state),
            // MapKey::new refuses these; equal values still hash alike.
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
