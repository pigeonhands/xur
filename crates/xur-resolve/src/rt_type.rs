//! Runtime type representation, used for runtime type checks and reflection.

use crate::def::{DefId, PrimTy};
use crate::native::NativeTypeId;

/// A type written in the source, as checked at runtime. Xur is checked
/// dynamically: where a type is written it is enforced when the value
/// arrives, and where it isn't (or is generic) anything goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RtType {
    /// A primitive builtin (`bool`, `str`, `bytes`, an int/float width, `map`,
    /// `record`, `type`). `PrimTy` is exactly the primitive subset of `RtType`,
    /// so there is one vocabulary for them — see [`PrimTy`].
    Prim(PrimTy),
    /// Not checked: no type, `_`, or a type parameter.
    Any,
    Unit,
    Tuple(Vec<RtType>),
    /// A list of the element type (`Any` for `[_]`, any list). Each list
    /// knows its element type, so a check compares that rather than the
    /// elements, in time independent of the list's length.
    List(Box<RtType>),
    /// A struct or enum defined in Xur, by its definition, with the type
    /// arguments written for its type parameters (`Option<Game>`), each
    /// checked against the fields of that parameter's type. Empty when
    /// none are written or none can be checked.
    Adt {
        def: DefId,
        name: String,
        args: Vec<RtType>,
    },
    Native {
        id: NativeTypeId,
        name: String,
    },
    /// `*T`, a raw pointer to a `T` (`Any` for `*_`, a pointer to anything).
    Ptr(Box<RtType>),
    /// A function type `fn(A, B) -> C`.
    Fn {
        params: Vec<RtType>,
        ret: Box<RtType>,
    },
}

impl std::fmt::Display for RtType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Prim(p) => f.write_str(p.name()),
            Self::Any => f.write_str("_"),
            Self::Unit => f.write_str("()"),
            Self::Tuple(tys) => {
                let tys: Vec<_> = tys.iter().map(ToString::to_string).collect();
                write!(f, "({})", tys.join(", "))
            }
            Self::Ptr(pointee) => write!(f, "*{pointee}"),
            Self::List(elem) => write!(f, "[{elem}]"),
            Self::Adt { name, args, .. } if !args.is_empty() => {
                let args: Vec<_> = args.iter().map(ToString::to_string).collect();
                write!(f, "{name}<{}>", args.join(", "))
            }
            Self::Adt { name, .. } | Self::Native { name, .. } => f.write_str(name),
            Self::Fn { params, ret } => {
                let params: Vec<_> = params.iter().map(ToString::to_string).collect();
                write!(f, "fn({}) -> {}", params.join(", "), ret)
            }
        }
    }
}

impl From<PrimTy> for RtType {
    fn from(p: PrimTy) -> Self {
        RtType::Prim(p)
    }
}

impl From<IntKind> for RtType {
    fn from(k: IntKind) -> Self {
        RtType::Prim(PrimTy::Int(k))
    }
}

impl From<FloatKind> for RtType {
    fn from(k: FloatKind) -> Self {
        RtType::Prim(PrimTy::Float(k))
    }
}

impl RtType {
    /// The primitive, if this type is one.
    pub fn as_prim(&self) -> Option<PrimTy> {
        if let RtType::Prim(p) = self {
            Some(*p)
        } else {
            None
        }
    }
}

/// A float type (`f32` or `f64`), the single source of truth for its name and
/// width, so two float types compare as an enum rather than by string.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    strum::IntoStaticStr,
    strum::EnumString,
    strum::EnumIter,
)]
#[strum(serialize_all = "lowercase")]
pub enum FloatKind {
    F32,
    F64,
}

impl FloatKind {
    /// The type's name, `"f32"` or `"f64"`.
    pub fn name(self) -> &'static str {
        self.into()
    }

    /// The type's width in bytes.
    pub fn bytes(self) -> u8 {
        match self {
            Self::F32 => 4,
            Self::F64 => 8,
        }
    }
}

/// An integer type: the eight fixed-width kinds plus pointer-width `usize`/
/// `isize`. The single source of truth for an int type's name and value range
/// (what `RtType::Int` and `IntValue` both key off), so comparing two int types
/// is an enum comparison rather than a string compare.
// `#[repr(u32)]` + `strum::FromRepr` let the JIT carry a cast's target kind to
// the VM as the discriminant (`k as u32` / `IntKind::from_repr`) with no
// hand-written tag table on either side; see xur-jit.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    strum::IntoStaticStr,
    strum::EnumString,
    strum::EnumIter,
    strum::FromRepr,
)]
#[strum(serialize_all = "lowercase")]
#[repr(u32)]
pub enum IntKind {
    I8,
    I16,
    I32,
    I64,
    Isize,
    U8,
    U16,
    U32,
    U64,
    Usize,
}

impl IntKind {
    /// The type's name, e.g. `"i64"` or `"usize"`.
    pub fn name(self) -> &'static str {
        self.into()
    }

    /// Whether the type is signed.
    pub fn is_signed(self) -> bool {
        matches!(
            self,
            Self::I8 | Self::I16 | Self::I32 | Self::I64 | Self::Isize
        )
    }

    /// The smallest value the type can hold. `isize`/`usize` use the host
    /// target's pointer width (e.g. `i32`/`u32` range on a 32-bit build).
    pub fn min(self) -> i128 {
        match self {
            Self::I8 => i8::MIN as i128,
            Self::I16 => i16::MIN as i128,
            Self::I32 => i32::MIN as i128,
            Self::I64 => i64::MIN as i128,
            Self::Isize => isize::MIN as i128,
            Self::U8 | Self::U16 | Self::U32 | Self::U64 | Self::Usize => 0,
        }
    }

    /// The largest value the type can hold. `isize`/`usize` use the host
    /// target's pointer width (e.g. `i32`/`u32` range on a 32-bit build).
    pub fn max(self) -> i128 {
        match self {
            Self::I8 => i8::MAX as i128,
            Self::I16 => i16::MAX as i128,
            Self::I32 => i32::MAX as i128,
            Self::I64 => i64::MAX as i128,
            Self::Isize => isize::MAX as i128,
            Self::U8 => u8::MAX as i128,
            Self::U16 => u16::MAX as i128,
            Self::U32 => u32::MAX as i128,
            Self::U64 => u64::MAX as i128,
            Self::Usize => usize::MAX as i128,
        }
    }
}
