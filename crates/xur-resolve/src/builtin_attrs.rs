//! The attributes the language itself reads: `#[repr(inttype)]`,
//! `#[decorate(..)]`, `#[try(..)]` and `#[coerce(strict)]`.
//!
//! [`BuiltinAttrs`] is read once from an item's attributes, through
//! [`NormalizedAttr`], and kept by the [`ItemIndex`](crate::ItemIndex);
//! the later stages ask it instead of looking at attribute syntax.

use xur_ast::{Attribute, Lit, LitKind};
use xur_span::Symbol;

use crate::normalized_attr::{NormalizedArgument, NormalizedAttr};
use crate::repr::ReprInt;

/// What the language's own attributes on one item say.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BuiltinAttrs {
    repr: Option<ReprInt>,
    decorated: bool,
    decorators: Vec<DecoratorAttr>,
    has_try: bool,
    try_unwrap: Option<String>,
    coerce_strict: bool,
}

/// One decorator of a `#[decorate(..)]`: `logged`, or `repeat(3)` with its
/// literal arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecoratorAttr {
    /// The path written for the decorator, a segment each.
    pub path: Vec<Symbol>,
    /// The literals in its parentheses, in order.
    pub arguments: Vec<Lit>,
}

impl BuiltinAttrs {
    /// Reads the language's attributes among `attrs`. Each is named by one
    /// segment: `#[std::repr(u8)]` is not `#[repr(u8)]`.
    pub fn read(attrs: &[Attribute]) -> Self {
        let mut read = Self::default();
        for attr in attrs {
            let attr = NormalizedAttr::new(attr);
            if attr.name.is("repr") {
                read.repr = read.repr.or_else(|| repr_int(&attr));
            } else if attr.name.is("decorate") {
                read.decorated = true;
                read.decorators.extend(decorators(&attr));
            } else if attr.name.is("try") {
                read.has_try = true;
                if read.try_unwrap.is_none() {
                    read.try_unwrap = try_unwrap(&attr);
                }
            } else if attr.name.is("coerce") {
                read.coerce_strict |= coerce_strict(&attr);
            }
        }
        read
    }

    /// The integer type of `#[repr(inttype)]`, by name: `"u8"`.
    pub fn repr_int(&self) -> Option<&'static str> {
        self.repr.map(ReprInt::name)
    }

    pub(crate) fn repr(&self) -> Option<ReprInt> {
        self.repr
    }

    /// Whether there is a `#[decorate]`, with or without decorators.
    pub fn is_decorated(&self) -> bool {
        self.decorated
    }

    /// The decorators of every `#[decorate(..)]`, in the order written.
    pub fn decorators(&self) -> &[DecoratorAttr] {
        &self.decorators
    }

    /// Whether there is a `#[try]`, in any form.
    pub fn has_try(&self) -> bool {
        self.has_try
    }

    /// The variant named by `#[try(unwrap = "Variant")]`.
    pub fn try_unwrap(&self) -> Option<&str> {
        self.try_unwrap.as_deref()
    }

    /// Whether there is a `#[coerce(strict)]`.
    pub fn is_coerce_strict(&self) -> bool {
        self.coerce_strict
    }
}

/// The integer type a `#[repr(..)]` names in its list. The last segment of
/// a name is what counts, whatever follows the name.
fn repr_int(attr: &NormalizedAttr) -> Option<ReprInt> {
    attr.list().iter().find_map(|argument| match argument {
        NormalizedArgument::Word(name)
        | NormalizedArgument::Pair(name, _)
        | NormalizedArgument::List(name, _) => ReprInt::named(name.last()?.as_str()),
        NormalizedArgument::Literal(_) => None,
    })
}

/// Every named element of a `#[decorate(..)]` list is a decorator; the
/// literals in an element's own list are its arguments.
fn decorators(attr: &NormalizedAttr) -> impl Iterator<Item = DecoratorAttr> + '_ {
    attr.list().iter().filter_map(|argument| {
        let (name, arguments) = match argument {
            NormalizedArgument::Word(name) | NormalizedArgument::Pair(name, _) => {
                (name, Vec::new())
            }
            NormalizedArgument::List(name, inner) => {
                let literals = inner.iter().filter_map(|argument| match argument {
                    NormalizedArgument::Literal(lit) => Some(lit.clone()),
                    NormalizedArgument::Word(_)
                    | NormalizedArgument::Pair(..)
                    | NormalizedArgument::List(..) => None,
                });
                (name, literals.collect())
            }
            NormalizedArgument::Literal(_) => return None,
        };
        Some(DecoratorAttr {
            path: name.segments().to_vec(),
            arguments,
        })
    })
}

/// The string of the first `unwrap = "Variant"` in a `#[try(..)]` list.
fn try_unwrap(attr: &NormalizedAttr) -> Option<String> {
    attr.list().iter().find_map(|argument| match argument {
        NormalizedArgument::Pair(name, lit) if name.is("unwrap") => match &lit.kind {
            LitKind::Str(variant) => Some(variant.to_string()),
            LitKind::ByteStr(_)
            | LitKind::Int(_)
            | LitKind::Float(_)
            | LitKind::Bool(_)
            | LitKind::Err => None,
        },
        NormalizedArgument::Pair(..)
        | NormalizedArgument::Word(_)
        | NormalizedArgument::List(..)
        | NormalizedArgument::Literal(_) => None,
    })
}

/// Whether a `#[coerce(..)]` list names `strict`.
fn coerce_strict(attr: &NormalizedAttr) -> bool {
    attr.list().iter().any(|argument| match argument {
        NormalizedArgument::Word(name)
        | NormalizedArgument::Pair(name, _)
        | NormalizedArgument::List(name, _) => name.is("strict"),
        NormalizedArgument::Literal(_) => false,
    })
}
