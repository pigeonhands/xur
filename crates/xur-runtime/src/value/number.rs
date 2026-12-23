//! Integers and floats, which keep the width they were created with.

use std::fmt;
use std::hash::{Hash, Hasher};

use xur_resolve::{FloatKind, IntKind, RtType};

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

    /// The value negated, in its own type, wrapping on overflow (`-i8::MIN`
    /// is `i8::MIN`). `None` for a value of an unsigned type, which has no
    /// negative values. An untyped literal stays untyped (`-5` is a literal
    /// too).
    pub fn negated(self) -> Option<Self> {
        match self {
            Self::Untyped(v) => Some(Self::Untyped(v.wrapping_neg())),
            typed if typed.is_signed() => Some(Self::wrap(
                typed.to_i128().wrapping_neg(),
                true,
                typed.width(),
            )),
            _ => None,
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

    /// Which float type this value is of.
    pub fn kind(self) -> FloatKind {
        match self {
            Self::F32(_) => FloatKind::F32,
            Self::F64(_) => FloatKind::F64,
        }
    }

    /// This value as a float of type `kind`, rounded to the nearest one.
    pub fn as_type(self, kind: FloatKind) -> Self {
        match kind {
            FloatKind::F32 => Self::F32(self.as_f32()),
            FloatKind::F64 => Self::F64(self.as_f64()),
        }
    }

    /// This value's type, preserving width.
    pub fn rt_type(self) -> RtType {
        RtType::from(self.kind())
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A signed integer negates in its own type, wrapping; an unsigned one
    /// has no negation.
    #[test]
    fn only_signed_integers_and_literals_negate() {
        assert!(IntValue::U8(200).negated().is_none());
        assert!(IntValue::U64(u64::MAX).negated().is_none());
        assert!(IntValue::Usize(5).negated().is_none());
        assert!(matches!(
            IntValue::I16(7).negated(),
            Some(IntValue::I16(-7))
        ));
        assert!(matches!(
            IntValue::Isize(7).negated(),
            Some(IntValue::Isize(-7)) | Some(IntValue::I64(-7))
        ));
        assert!(matches!(
            IntValue::I8(i8::MIN).negated(),
            Some(IntValue::I8(i8::MIN))
        ));
        assert!(matches!(
            IntValue::Untyped(200).negated(),
            Some(IntValue::Untyped(-200))
        ));
    }
}
