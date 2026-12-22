//! Registered attributes: a generic, extensible alternative to hardcoding each
//! attribute at its own site.
//!
//! An attribute is registered on the `Registry` with a `#[derive(Facet)]` type
//! (see `xur_runtime`), its arguments are parsed into that type during name
//! resolution, and the typed value is stored per target in
//! [`crate::Resolutions`] for any consumer to query. This module holds the
//! facet-free pieces (so `xur-resolve` needn't depend on the runtime): the
//! kinds, the store key, and the normalized argument input that crosses to the
//! runtime parser.

use xur_span::Span;

use crate::DefId;

/// Where an attribute is allowed to appear (for validation and to know which
/// nodes to scan).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttributeKind {
    /// An inner attribute on a whole module/file, written `#![name]`.
    Module,
    Fn,
    Struct,
    Enum,
    Field,
    Variant,
}

impl AttributeKind {
    /// What the attribute goes on, with its article: "a function".
    pub fn descr(self) -> &'static str {
        match self {
            Self::Module => "a module",
            Self::Fn => "a function",
            Self::Struct => "a struct",
            Self::Enum => "an enum",
            Self::Field => "a field",
            Self::Variant => "a variant",
        }
    }
}

/// The node an attribute is attached to — the key in the attribute store.
/// Fields and variants have no `DefId`, so they are keyed by their parent plus
/// an index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AttrTarget {
    /// A whole module, keyed by its module `DefId` — inner `#![name]` attrs.
    Module(DefId),
    Item(DefId),
    Field(DefId, u32),
    Variant(DefId, u32),
}

/// A literal in an attribute argument, keeping its kind so the runtime parser
/// can build a typed value (an int field vs a string field, etc.).
#[derive(Debug, Clone)]
pub enum AttrLit {
    Int(i64),
    Str(String),
    Bool(bool),
    Float(f64),
}

/// A normalized `#[name(...)]` attribute's arguments, free of the AST and of
/// facet so it can cross from resolution to the runtime parser (mirroring how
/// `MacroTrigger` carries `attr_args`). Bare words (`always`, `strict`) go in
/// `words`; `name = lit` pairs (`offset = 100`) go in `pairs`; plain literals
/// (`0, 100` in `#[range(0, 100)]`) go in `args`, in order; a name with a
/// list of its own (`align(4)`) goes in `lists` with that list's input. A
/// name of several segments is joined with `::` (`a::b`).
///
/// Derived from the attribute by
/// [`NormalizedAttr::native_input`](crate::NormalizedAttr::native_input).
#[derive(Debug, Clone, Default)]
pub struct AttrInput {
    pub words: Vec<String>,
    pub pairs: Vec<(String, AttrLit)>,
    pub args: Vec<AttrLit>,
    pub lists: Vec<(String, AttrInput)>,
    pub span: Option<Span>,
}

/// An error parsing an attribute's arguments into its registered type.
#[derive(Debug, Clone)]
pub struct AttrError {
    pub message: String,
    pub span: Option<Span>,
}

impl AttrError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            span: None,
        }
    }
}
