//! The instruction set.
//!
//! A [`Function`] is a control-flow graph of [`Block`]s over virtual
//! registers. Each block runs its instructions in order and ends in a
//! [`Terminator`] that picks the next block. Registers hold dynamically
//! typed values; nothing here assumes types, so the same code is
//! interpreted as it stands and compiled by a JIT that specialises it.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use xur_ast::{BinOpKind, UnOp};
use xur_resolve::{DefId, ModuleIdx, NativeFnId, NativeTypeId};
use xur_span::{Span, Symbol};

/// A virtual register of a function.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Reg(pub u32);

impl fmt::Debug for Reg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "r{}", self.0)
    }
}

/// A basic block of a function; `BlockId(0)` is the entry.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlockId(pub u32);

impl fmt::Debug for BlockId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "bb{}", self.0)
    }
}

#[derive(Debug, Clone)]
pub struct Function {
    /// The function's path, e.g. `Shape::area`, or `<closure>`.
    pub name: String,
    /// The module the function is in, for module-relative operations such
    /// as `std::import` of a relative path.
    pub module: ModuleIdx,
    /// For a closure, the number of captured values, passed in the first
    /// registers.
    pub captures: u32,
    /// The number of parameters, passed in the registers after the
    /// captures.
    pub params: u32,
    pub registers: u32,
    /// How many of `type_params` come from the enclosing impl block.
    pub impl_type_param_count: u32,
    /// The function's type parameters, which calls bind by position.
    pub type_params: Vec<Symbol>,
    /// Which type parameters are required (`T!`): the caller must provide
    /// a concrete type, not `_`.
    pub type_param_required: Vec<bool>,
    /// For each parameter, the type-parameter index it uses, if any.
    /// Enables runtime inference of generic args from argument values.
    pub param_type_params: Vec<Option<u32>>,
    /// The declared name of each parameter, for reflection.
    pub param_names: Vec<Option<Symbol>>,
    /// The declared type of each parameter, for reflection.
    pub param_types: Vec<Option<RtType>>,
    /// For a closure, the declared type of each captured variable (`None`
    /// where it has none): the type written on the `let` or parameter that
    /// introduced it. Not checked when a variable is assigned, so a user of
    /// it checks the captured value first.
    pub capture_types: Vec<Option<RtType>>,
    /// For a closure, whether its code writes any register a capture
    /// arrives in. One that doesn't leaves its captures as they were, so
    /// its caller has nothing to store back after a call.
    pub assigns_captures: bool,
    /// The declared return type, for reflection.
    pub ret_type: Option<RtType>,
    pub decorators: Vec<Decorator>,
    pub blocks: Vec<Block>,
    /// The bodies of closures created by this function, by index.
    pub closures: Vec<Arc<Function>>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct Block {
    pub insts: Vec<Inst>,
    pub term: Terminator,
    /// Where the terminator came from, for its runtime errors.
    pub term_span: Span,
}

/// How a list literal's element type is decided.
#[derive(Debug, Clone, PartialEq)]
pub enum LitElem {
    /// From its items, as it's built.
    Items,
    /// Its items are all integer literals, whose width nothing has said:
    /// it's left undecided, so the first list type written for it gives
    /// their width (`[i64]` if it's needed first).
    Ints,
    /// The literal is where `[ty]` is written: it's built as one, each
    /// item checked (and an integer retyped) as it goes in.
    Written(RtType),
}

#[derive(Debug, Clone)]
pub struct Inst {
    pub kind: InstKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Constant {
    Unit,
    Bool(bool),
    /// An integer literal that fits an `i64`. Its value has no integer type
    /// yet: it takes the type of what it first meets.
    Int(i64),
    /// An integer literal above `i64::MAX`, which can only be a `u64`.
    UInt(u64),
    Float(f64),
    Str(Arc<str>),
    Bytes(Arc<[u8]>),
}

impl Constant {
    /// The constant for the integer literal `value`; this is the one place
    /// a literal's value is narrowed. `None` if it is outside
    /// `i64::MIN..=u64::MAX`, which the parser never produces.
    pub fn int(value: i128) -> Option<Self> {
        match i64::try_from(value) {
            Ok(value) => Some(Self::Int(value)),
            Err(_) => u64::try_from(value).ok().map(Self::UInt),
        }
    }
}

/// A definition used as a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefRef {
    /// A function written in Xur.
    Fn(DefId),
    /// A tuple struct's or tuple variant's constructor, as a function.
    Ctor(DefId),
    /// A constant, evaluated the first time it is used.
    Const(DefId),
    Module(DefId),
    Native(NativeFnId),
}

impl DefRef {
    /// `(kind, raw id)`, for passing a `DefRef` across the JIT's native ABI,
    /// where compiled code can only hold integers. [`DefRef::from_abi`] inverts
    /// it; both live here so the JIT and the VM agree on the numbering.
    pub fn to_abi(self) -> (u32, u32) {
        match self {
            DefRef::Fn(def) => (0, def.as_u32()),
            DefRef::Ctor(def) => (1, def.as_u32()),
            DefRef::Const(def) => (2, def.as_u32()),
            DefRef::Module(def) => (3, def.as_u32()),
            DefRef::Native(id) => (4, id.0),
        }
    }

    /// The `DefRef` that [`DefRef::to_abi`] encoded as `(kind, id)`, or `None`
    /// for a kind it never produces.
    pub fn from_abi(kind: u32, id: u32) -> Option<DefRef> {
        Some(match kind {
            0 => DefRef::Fn(DefId::from_u32(id)),
            1 => DefRef::Ctor(DefId::from_u32(id)),
            2 => DefRef::Const(DefId::from_u32(id)),
            3 => DefRef::Module(DefId::from_u32(id)),
            4 => DefRef::Native(NativeFnId(id)),
            _ => return None,
        })
    }
}

pub use xur_resolve::RtType;

/// A decorator applied to a function: `#[decorate(wrapper)]` or
/// `#[decorate(wrapper(1, "tag"))]`.
#[derive(Debug, Clone)]
pub struct Decorator {
    pub def: DefRef,
    pub args: Vec<Constant>,
}

/// The fields a record is built with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordFields {
    /// `E::V(a, b)`, or none for `E::V`.
    Positional(Vec<Reg>),
    /// `E::V { x: a, y: b }`, as written.
    Named(Vec<(Symbol, Reg)>),
}

/// A type argument of a call, as in `type_name::<T>()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeArg {
    /// A type known when the code was lowered: its name, the struct, enum or
    /// native type it is (if any), and the full structured type (`fn(..) ->
    /// ..`, tuples, `*T`, …) so native code can inspect a turbofish argument.
    Named {
        name: String,
        def: Option<DefId>,
        ty: RtType,
    },
    /// The caller's type parameter with this index.
    Param(u32),
    /// `@`: record mode — values are coerced to records, and `T::new()`
    /// creates an empty record.
    Record,
}

/// The struct constructor a field instruction last met and the field's index
/// in it, so the next access to the same type indexes straight in instead of
/// looking the name up. A hit needs the value's constructor to equal the
/// cached one, and a constructor's field order never changes, so the cache
/// never needs invalidating. Lowered code is shared between threads, hence the
/// atomic; a relaxed load costs the same as a plain one.
#[derive(Default)]
pub struct FieldSlot(AtomicU64);

impl FieldSlot {
    /// The cached index of the field, if the slot was filled for `ctor`.
    #[inline]
    pub fn index_for(&self, ctor: DefId) -> Option<usize> {
        let packed = self.0.load(Ordering::Relaxed);
        (packed >> 32 == u64::from(ctor.as_u32()) + 1).then_some(packed as u32 as usize)
    }

    /// Records that the field is at `index` in values built by `ctor`.
    pub fn remember(&self, ctor: DefId, index: usize) {
        let Ok(index) = u32::try_from(index) else {
            return;
        };
        let packed = ((u64::from(ctor.as_u32()) + 1) << 32) | u64::from(index);
        self.0.store(packed, Ordering::Relaxed);
    }
}

impl Clone for FieldSlot {
    fn clone(&self) -> Self {
        Self(AtomicU64::new(self.0.load(Ordering::Relaxed)))
    }
}

impl fmt::Debug for FieldSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FieldSlot")
    }
}

#[derive(Debug, Clone)]
pub enum InstKind {
    Const {
        dst: Reg,
        value: Constant,
    },
    Copy {
        dst: Reg,
        src: Reg,
    },
    /// Stores `src` in the variable `dst`, which has no written type: the
    /// value is converted to the type of the one `dst` holds, and raises if it
    /// can't be. `may_be_unset` is for a variable declared without a value,
    /// which takes its type from the first one it is given.
    Assign {
        dst: Reg,
        src: Reg,
        may_be_unset: bool,
    },
    /// `lhs op rhs` stored in the variable `dst` as [`Assign`](Self::Assign)
    /// stores a value: the two instructions in one, which
    /// [`fold_copies`](crate::fold_copies) makes of them.
    AssignBinary {
        dst: Reg,
        op: BinOpKind,
        lhs: Reg,
        rhs: Reg,
    },
    Def {
        dst: Reg,
        def: DefRef,
    },
    Unary {
        dst: Reg,
        op: UnOp,
        src: Reg,
    },
    /// Every binary operator but the short-circuiting `&&` and `||`, which
    /// are lowered to branches.
    Binary {
        dst: Reg,
        op: BinOpKind,
        lhs: Reg,
        rhs: Reg,
    },
    Call {
        dst: Reg,
        callee: Reg,
        args: Vec<Reg>,
        type_args: Vec<TypeArg>,
    },
    /// A direct call to a statically-known function (the common case: `f(x)`
    /// where `f` resolves to a function definition). Fuses the `Def`+`Call`
    /// pair the general form would use — the callee is named by `DefId`, so no
    /// function `Value` is materialised. Dispatched exactly as `Def`+`Call`
    /// (honouring decorators and generic `type_args`).
    CallStatic {
        dst: Reg,
        def: DefId,
        args: Vec<Reg>,
        type_args: Vec<TypeArg>,
    },
    /// `receiver.method(args)`, dispatched on the receiver at runtime.
    MethodCall {
        dst: Reg,
        receiver: Reg,
        method: Symbol,
        args: Vec<Reg>,
        /// Turbofish type arguments on the method (`x.m::<T>()`), carried so a
        /// native method can read them via `Context::type_args()`. Usually empty.
        type_args: Vec<TypeArg>,
    },
    /// `base.field`: a named field of a struct or native value, an element
    /// of a tuple by number, or a module's member.
    Field {
        dst: Reg,
        base: Reg,
        field: Symbol,
        slot: FieldSlot,
    },
    /// A copy of `base` with `field` set to `value`. Structs are values, so
    /// `p.x = 1` stores an updated copy back in `p`.
    SetField {
        dst: Reg,
        base: Reg,
        field: Symbol,
        value: Reg,
        slot: FieldSlot,
    },
    Index {
        dst: Reg,
        base: Reg,
        index: Reg,
    },
    SetIndex {
        base: Reg,
        index: Reg,
        value: Reg,
    },
    Tuple {
        dst: Reg,
        items: Vec<Reg>,
    },
    /// `[items]`, its element type decided as `elem` says.
    List {
        dst: Reg,
        items: Vec<Reg>,
        elem: LitElem,
    },
    /// `#{k: v, ...}`: keys and values are interleaved `[k0, v0, k1, v1, ...]`.
    Map {
        dst: Reg,
        entries: Vec<Reg>,
    },
    /// An instance of a struct or variant defined in Xur.
    Adt {
        dst: Reg,
        ctor: DefId,
        fields: Vec<Reg>,
    },
    Range {
        dst: Reg,
        start: Option<Reg>,
        end: Option<Reg>,
        inclusive: bool,
    },
    /// A closure running `closures[function]` of the current function,
    /// capturing the values in `captures`.
    Closure {
        dst: Reg,
        function: u32,
        captures: Vec<Reg>,
    },
    /// Whether `value` is an instance of the struct or variant `ctor`.
    IsCtor {
        dst: Reg,
        value: Reg,
        ctor: DefId,
    },
    /// `@{ a: 1, b: "x" }`: an anonymous record with named fields.
    RecordLit {
        dst: Reg,
        fields: Vec<(Symbol, Reg)>,
    },
    /// A record of the native type `ty`, registered from a Rust type's
    /// shape: of its enum variant `variant`, or the struct itself. The VM
    /// checks the fields against the shape.
    Record {
        dst: Reg,
        ty: NativeTypeId,
        variant: Option<Symbol>,
        fields: RecordFields,
    },
    /// Whether `value` is a record of `ty`, and of `variant` if given.
    IsRecord {
        dst: Reg,
        value: Reg,
        ty: NativeTypeId,
        variant: Option<Symbol>,
    },
    /// Whether `value` is a record with exactly `len` fields: a struct
    /// pattern without `..` must name them all.
    RecordArity {
        dst: Reg,
        value: Reg,
        len: u32,
    },
    /// Whether `value` is a tuple of `len` elements.
    IsTuple {
        dst: Reg,
        value: Reg,
        len: u32,
    },
    /// Whether `value` is a list of exactly `len` elements, or at least
    /// `len` when `at_least` is true.
    IsList {
        dst: Reg,
        value: Reg,
        len: u32,
        at_least: bool,
    },
    /// Element `index` of a tuple, or field `index` of a struct or variant.
    Project {
        dst: Reg,
        value: Reg,
        index: u32,
    },
    /// Fails at runtime unless `value` has type `ty`. When `coerce` is
    /// true (the `as` operator), Record → Adt coercion is attempted;
    /// otherwise the type must match exactly.
    CheckType {
        value: Reg,
        ty: RtType,
        coerce: bool,
    },
    /// Starts iterating over `iterable`, for a `for` loop.
    IterStart {
        dst: Reg,
        iterable: Reg,
    },
    /// `T::name(args)` where `T` is a type parameter, resolved and called
    /// at runtime. When `T` is a concrete type, dispatches to its associated
    /// function; when unresolved, falls back to record operations.
    TyParamCall {
        dst: Reg,
        type_param: u32,
        method: Symbol,
        args: Vec<Reg>,
    },
    /// A type used as a value: produces `Value::Type(ty)`.
    TypeLiteral {
        dst: Reg,
        ty: RtType,
    },
    /// `*ptr`: the address a pointer holds, as an integer. Nothing is read
    /// from memory; `ptr` not being a pointer is a runtime error.
    Deref {
        dst: Reg,
        ptr: Reg,
    },
    /// Whether `value` is the "unwrap" variant of a `#[try(unwrap = V)]`
    /// enum. At runtime: finds the parent enum, reads the attr, resolves
    /// the variant, and checks. `dst` is true when the variant matches;
    /// `inner` holds the unwrapped field 0 in that case.
    IsTryUnwrap {
        dst: Reg,
        inner: Reg,
        value: Reg,
    },
    /// Fails at runtime with `message`; lowered for code that resolution
    /// already reported as broken.
    Error {
        message: String,
    },
}

#[derive(Debug, Clone)]
pub enum Terminator {
    Goto(BlockId),
    Branch {
        cond: Reg,
        then: BlockId,
        otherwise: BlockId,
    },
    /// A comparison folded into the branch: evaluates `lhs <op> rhs` (one of the
    /// six comparison operators) and branches on the boolean, without
    /// materialising it in a register. `if a < b` / `while i < n` lower to this.
    BranchCmp {
        lhs: Reg,
        op: BinOpKind,
        rhs: Reg,
        then: BlockId,
        otherwise: BlockId,
    },
    Return(Reg),
    /// Returns `value` as a `?` early-return. Like [`Return`](Self::Return),
    /// but the VM, when tracing is on, records the `?` location so an error
    /// that reaches `main` shows the chain of `?`s it passed through.
    TryReturn(Reg),
    /// Advances the iterator `iter`: with its next item in `item`, continue
    /// at `body`; when it is exhausted, at `done`.
    Next {
        iter: Reg,
        item: Reg,
        body: BlockId,
        done: BlockId,
    },
    /// No pattern matched the value; a runtime error.
    NoMatch,
    /// Never reached: the end of code after a `return`, `break` or
    /// `continue`.
    Unreachable,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_field_slot_hits_only_for_the_constructor_it_remembers() {
        let slot = FieldSlot::default();
        let (a, b) = (DefId::from_u32(0), DefId::from_u32(7));
        assert_eq!(slot.index_for(a), None);
        slot.remember(a, 2);
        assert_eq!(slot.index_for(a), Some(2));
        assert_eq!(slot.index_for(b), None);
        slot.remember(b, 0);
        assert_eq!(slot.index_for(b), Some(0));
        assert_eq!(slot.index_for(a), None);
        assert_eq!(slot.clone().index_for(b), Some(0));
    }
}
