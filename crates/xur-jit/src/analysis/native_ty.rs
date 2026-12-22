//! The native representation of a register, and which of them a type is held in.

use super::*;

/// The native representation of a register: an integer of a given width and
/// signedness (booleans live as a signed 64-bit `0`/`1`), or a 32-/64-bit
/// float. xur has no implicit int/float coercion, so a register's type is
/// fixed and the operands of an operation share it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum NativeTy {
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    F32,
    F64,
    /// A boolean. Held as a 0/1 `i64` in registers (so branches and comparisons
    /// need no special handling), but boxed/unboxed as `Value::Bool` at the VM
    /// boundary — distinct from `I64` only there.
    Bool,
    /// The unit value `()`. Held as a `0` `i64` in registers, like a `Bool`,
    /// and boxed/unboxed as `Value::Unit` at the VM boundary. Only `==`/`!=`
    /// apply to it natively.
    Unit,
    /// An opaque heap `Value` (string, list, struct, …) the kernel never
    /// inspects natively. In increment B1 it is always a `*const Value`
    /// **borrowed** from the live call frame; its only use is as the receiver or
    /// an argument of a method call, which the VM dispatches. Held as a pointer
    /// (`i64`, host pointer width).
    Heap,
}

impl NativeTy {
    /// The Cranelift type a register of this native type lives in.
    pub(crate) fn clif(self) -> Type {
        match self {
            NativeTy::I8 | NativeTy::U8 => types::I8,
            NativeTy::I16 | NativeTy::U16 => types::I16,
            NativeTy::I32 | NativeTy::U32 => types::I32,
            NativeTy::I64 | NativeTy::U64 | NativeTy::Bool | NativeTy::Unit | NativeTy::Heap => {
                types::I64
            }
            NativeTy::F32 => types::F32,
            NativeTy::F64 => types::F64,
        }
    }

    /// The xur name of this representation, for [`Reject`] messages.
    pub(crate) fn name(self) -> &'static str {
        match self {
            NativeTy::I8 => "i8",
            NativeTy::I16 => "i16",
            NativeTy::I32 => "i32",
            NativeTy::I64 => "i64",
            NativeTy::U8 => "u8",
            NativeTy::U16 => "u16",
            NativeTy::U32 => "u32",
            NativeTy::U64 => "u64",
            NativeTy::F32 => "f32",
            NativeTy::F64 => "f64",
            NativeTy::Bool => "bool",
            NativeTy::Unit => "()",
            NativeTy::Heap => "a heap value",
        }
    }

    /// The type of `-x` for an `x` of this type: the signed integer of the same
    /// width for an unsigned one, otherwise unchanged.
    pub(crate) fn negated(self) -> NativeTy {
        match self {
            NativeTy::U8 => NativeTy::I8,
            NativeTy::U16 => NativeTy::I16,
            NativeTy::U32 => NativeTy::I32,
            NativeTy::U64 => NativeTy::I64,
            NativeTy::I8
            | NativeTy::I16
            | NativeTy::I32
            | NativeTy::I64
            | NativeTy::F32
            | NativeTy::F64
            | NativeTy::Bool
            | NativeTy::Unit
            | NativeTy::Heap => self,
        }
    }

    /// Whether this is an integer type (not a float, bool, unit or heap value).
    pub(crate) fn is_integer(self) -> bool {
        matches!(
            self,
            NativeTy::I8
                | NativeTy::I16
                | NativeTy::I32
                | NativeTy::I64
                | NativeTy::U8
                | NativeTy::U16
                | NativeTy::U32
                | NativeTy::U64
        )
    }

    /// Whether the integer `value` is in this integer type's range.
    pub(crate) fn holds(self, value: i64) -> bool {
        let value = i128::from(value);
        let bits = u32::from(self.bits());
        if self.is_signed() {
            let max = (1i128 << (bits - 1)) - 1;
            (-max - 1..=max).contains(&value)
        } else {
            (0..=(1i128 << bits) - 1).contains(&value)
        }
    }

    /// Whether every value of this type is an `i64` too: a signed integer,
    /// or an unsigned one narrower than 64 bits.
    pub(crate) fn widens_to_i64(self) -> bool {
        self.is_integer() && (self.is_signed() || self.bits() < 64)
    }

    pub(crate) fn is_heap(self) -> bool {
        matches!(self, NativeTy::Heap)
    }

    pub(crate) fn is_float(self) -> bool {
        matches!(self, NativeTy::F32 | NativeTy::F64)
    }

    /// Whether an integer type is signed (meaningless for floats; returns true).
    pub(crate) fn is_signed(self) -> bool {
        !matches!(
            self,
            NativeTy::U8 | NativeTy::U16 | NativeTy::U32 | NativeTy::U64
        )
    }

    /// The width in bits (8/16/32/64 for ints; 32/64 for floats).
    pub(crate) fn bits(self) -> u8 {
        match self {
            NativeTy::I8 | NativeTy::U8 => 8,
            NativeTy::I16 | NativeTy::U16 => 16,
            NativeTy::I32 | NativeTy::U32 | NativeTy::F32 => 32,
            NativeTy::I64
            | NativeTy::U64
            | NativeTy::F64
            | NativeTy::Bool
            | NativeTy::Unit
            | NativeTy::Heap => 64,
        }
    }

    /// The width in bytes (for `IntValue::wrap`).
    pub(crate) fn byte_width(self) -> u8 {
        self.bits() / 8
    }

    /// What a cell holding a value of this type is marked as when it
    /// crosses to a helper.
    pub(crate) fn cell_kind(self) -> CellKind {
        match self {
            NativeTy::I8 => CellKind::I8,
            NativeTy::I16 => CellKind::I16,
            NativeTy::I32 => CellKind::I32,
            NativeTy::I64 => CellKind::I64,
            NativeTy::U8 => CellKind::U8,
            NativeTy::U16 => CellKind::U16,
            NativeTy::U32 => CellKind::U32,
            NativeTy::U64 => CellKind::U64,
            NativeTy::F32 => CellKind::F32,
            NativeTy::F64 => CellKind::F64,
            NativeTy::Bool => CellKind::Bool,
            NativeTy::Heap => CellKind::Heap,
            NativeTy::Unit => CellKind::Unit,
        }
    }

    /// [`cell_kind`](Self::cell_kind) as the number that crosses the ABI.
    pub(crate) fn tag(self) -> u32 {
        self.cell_kind() as u32
    }
}

/// The native type of an integer kind. `isize`/`usize` are the host pointer
/// width (64-bit; the JIT only runs on the host); their exact kind isn't
/// preserved in the register — width-8 results box as I64/U64, which matches the
/// interpreter's own arithmetic (its `int_arith` fast path has no isize/usize
/// arms, so they fall to `wrap(.., 8)` = I64/U64).
pub(crate) fn int_native_ty(k: IntKind) -> NativeTy {
    match k {
        IntKind::I8 => NativeTy::I8,
        IntKind::I16 => NativeTy::I16,
        IntKind::I32 => NativeTy::I32,
        IntKind::I64 | IntKind::Isize => NativeTy::I64,
        IntKind::U8 => NativeTy::U8,
        IntKind::U16 => NativeTy::U16,
        IntKind::U32 => NativeTy::U32,
        IntKind::U64 | IntKind::Usize => NativeTy::U64,
    }
}

/// Whether a `check` of a heap value against `ty` is made by calling the
/// VM: every heap type but those a check may coerce into, a struct or enum
/// (from an untyped record) and `record` (from a struct), which the kernel
/// doesn't check.
pub(crate) fn checks_heap_type(ty: &RtType) -> bool {
    native_ty(ty) == Some(NativeTy::Heap)
        && !matches!(ty, RtType::Adt { .. } | RtType::Prim(PrimTy::Record))
}

/// The native type of an `RtType` the kernel can hold, or `None` for anything
/// else (strings, heap types, raw pointers — all unsupported).
pub(crate) fn native_ty(ty: &RtType) -> Option<NativeTy> {
    match ty {
        RtType::Prim(PrimTy::Int(k)) => Some(int_native_ty(*k)),
        RtType::Prim(PrimTy::Float(FloatKind::F64)) => Some(NativeTy::F64),
        RtType::Prim(PrimTy::Float(FloatKind::F32)) => Some(NativeTy::F32),
        // A boolean is a 0/1 i64 in registers but its own native type, so it
        // boxes/unboxes as `Value::Bool` at the VM boundary.
        RtType::Prim(PrimTy::Bool) => Some(NativeTy::Bool),
        RtType::Unit => Some(NativeTy::Unit),
        // Heap values: the kernel holds them opaquely (as a borrowed pointer in
        // B1) and only passes them to method-call dispatch.
        RtType::Prim(PrimTy::Str | PrimTy::Bytes | PrimTy::Map | PrimTy::Record | PrimTy::Type)
        | RtType::Tuple(_)
        | RtType::List(_)
        | RtType::Adt { .. }
        | RtType::Native { .. }
        | RtType::Fn { .. } => Some(NativeTy::Heap),
        // `*T` raw pointers and `_`/type params (`Any`) aren't handled.
        RtType::Ptr | RtType::Any => None,
    }
}

/// The native type a parameter declared as `ty` is held in. A type parameter
/// (`x: T`, lowered as no type) is held as `Heap`: a heap register is a whole
/// `Value` slot, so it holds whatever the caller passes, an int included, as
/// long as no native operation uses it (one that does pins the register to a
/// native type, and the conflict rejects the function). `None` for a declared
/// type the JIT can't hold (a raw pointer, unit).
pub(super) fn param_native_ty(ty: Option<&RtType>) -> Option<NativeTy> {
    match ty {
        None | Some(RtType::Any) => Some(NativeTy::Heap),
        // The wrapper has no loader for a `()` argument (and one is rare).
        Some(RtType::Unit) => None,
        Some(ty) => native_ty(ty),
    }
}
