use std::sync::Arc;

use xur_span::Span;

/// A literal whose value has been decoded from its token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lit {
    pub kind: LitKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LitKind {
    /// The string's value, with escape sequences resolved. The text is
    /// owned by the tree and freed with it; it is not interned, as most
    /// strings in a program are written once.
    Str(Arc<str>),
    /// A byte string's value, `b"..."`, with escape sequences resolved.
    ByteStr(Arc<[u8]>),
    /// An integer, with the sign of a literal written `-5`. The parser only
    /// produces values from [`LitKind::INT_MIN`] to [`LitKind::INT_MAX`]:
    /// every `i64` and every `u64`.
    Int(i128),
    /// The digits with `_` separators removed, after a `-` for a negative
    /// literal. Floats are kept as text until a type is known, so no
    /// precision is lost here.
    Float(Arc<str>),
    Bool(bool),
    /// A literal that failed to decode; the error has already been reported.
    Err,
}

impl LitKind {
    /// The least integer a literal can denote, `i64::MIN`.
    pub const INT_MIN: i128 = i64::MIN as i128;
    /// The greatest integer a literal can denote, `u64::MAX`.
    pub const INT_MAX: i128 = u64::MAX as i128;
}
