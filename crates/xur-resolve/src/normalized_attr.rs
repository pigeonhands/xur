//! One reading of an attribute's syntax, which every consumer starts from.
//!
//! [`NormalizedAttr`] keeps everything an attribute may be written with:
//! names of several segments (`a::b`), typed literals, plain literals in a
//! list, and lists inside lists (`repr(align(4))`). The views the consumers
//! take are derived from it and nowhere else:
//!
//! * [`NormalizedAttr::native_input`]: the [`AttrInput`] a registered
//!   native attribute is parsed from;
//! * [`NormalizedAttr::macro_arguments`] and
//!   [`NormalizedAttr::macro_attr`]: the strings a macro expander is given;
//! * [`BuiltinAttrs`](crate::BuiltinAttrs): the attributes the language
//!   itself reads.

use xur_ast::{Attribute, Lit, LitKind, MetaItem, MetaItemInner, MetaItemKind, Path};
use xur_span::{Span, Symbol};

use crate::attributes::{AttrInput, AttrLit};
use crate::macros::{MacroArguments, MacroAttr};

/// The name of an attribute or of one of its arguments: `repr`, or
/// `std::mark` with its segments in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttrName {
    segments: Vec<Symbol>,
}

impl AttrName {
    fn of(path: &Path) -> Self {
        Self {
            segments: path
                .segments
                .iter()
                .map(|segment| segment.ident.name)
                .collect(),
        }
    }

    /// The segments of the name, in order.
    pub fn segments(&self) -> &[Symbol] {
        &self.segments
    }

    /// The name if it has one segment: `repr`, but not `std::repr`.
    pub fn single(&self) -> Option<Symbol> {
        match self.segments[..] {
            [name] => Some(name),
            _ => None,
        }
    }

    /// The last segment: `mark` of `std::mark`.
    pub fn last(&self) -> Option<Symbol> {
        self.segments.last().copied()
    }

    /// Whether the name is the one segment `name`.
    pub fn is(&self, name: &str) -> bool {
        self.single().is_some_and(|single| single.as_str() == name)
    }

    /// The name as written, segments joined with `::`.
    pub fn joined(&self) -> String {
        let segments: Vec<&str> = self.segments.iter().map(|name| name.as_str()).collect();
        segments.join("::")
    }
}

/// An attribute: its name and what is written after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedAttr {
    pub name: AttrName,
    pub arguments: NormalizedArguments,
    /// The attribute's contents, between the brackets.
    pub span: Span,
}

/// What follows an attribute's name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NormalizedArguments {
    /// Nothing: `#[jit]`.
    None,
    /// `= literal`: `#[mono_field = "health"]`.
    Value(Lit),
    /// A list in parentheses: `#[range(0, 100)]`.
    List(Vec<NormalizedArgument>),
}

/// One element of an attribute's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NormalizedArgument {
    /// A name alone: `strict`, `a::b`.
    Word(AttrName),
    /// `name = literal`: `offset = 8`, `a::b = 1`.
    Pair(AttrName, Lit),
    /// A name with a list of its own: `align(4)`.
    List(AttrName, Vec<NormalizedArgument>),
    /// A literal alone: `100`, `"text"`.
    Literal(Lit),
}

impl NormalizedAttr {
    /// Reads the attribute `attr`.
    pub fn new(attr: &Attribute) -> Self {
        Self::of_meta(&attr.meta)
    }

    fn of_meta(meta: &MetaItem) -> Self {
        let arguments = match &meta.kind {
            MetaItemKind::Word => NormalizedArguments::None,
            MetaItemKind::NameValue(lit) => NormalizedArguments::Value(lit.clone()),
            MetaItemKind::List(items) => NormalizedArguments::List(normalize_list(items)),
        };
        Self {
            name: AttrName::of(&meta.path),
            arguments,
            span: meta.span,
        }
    }

    /// The elements of the attribute's list; none if it has no list.
    pub fn list(&self) -> &[NormalizedArgument] {
        match &self.arguments {
            NormalizedArguments::List(arguments) => arguments,
            NormalizedArguments::None | NormalizedArguments::Value(_) => &[],
        }
    }

    /// What a registered native attribute is parsed from: names alone in
    /// `words`, `name = literal` in `pairs`, plain literals in `args` and
    /// names with a list of their own in `lists`. A name of several
    /// segments is given joined with `::`.
    pub fn native_input(&self) -> AttrInput {
        let mut input = native_input_of(self.list());
        input.span = Some(self.span);
        input
    }

    /// What a macro triggered by this attribute is given. `#[name = "v"]`
    /// is the one pair `value = "v"`.
    pub fn macro_arguments(&self) -> MacroArguments {
        match &self.arguments {
            NormalizedArguments::None => MacroArguments::default(),
            NormalizedArguments::Value(lit) => MacroArguments {
                pairs: vec![("value".to_owned(), macro_text(lit))],
                literals: Vec::new(),
            },
            NormalizedArguments::List(arguments) => macro_arguments_of(arguments),
        }
    }

    /// What a macro is given for this attribute on a field or function of
    /// the item it expands. An attribute named by a path of several
    /// segments has an empty name.
    pub fn macro_attr(&self) -> MacroAttr {
        let name = self
            .name
            .single()
            .map(|name| name.to_string())
            .unwrap_or_default();
        let (arguments, value) = match &self.arguments {
            NormalizedArguments::None => (MacroArguments::default(), None),
            NormalizedArguments::Value(lit) => (MacroArguments::default(), Some(macro_text(lit))),
            NormalizedArguments::List(arguments) => (macro_arguments_of(arguments), None),
        };
        MacroAttr {
            name,
            args: arguments.pairs,
            literals: arguments.literals,
            value,
        }
    }
}

fn normalize_list(items: &[MetaItemInner]) -> Vec<NormalizedArgument> {
    items
        .iter()
        .map(|item| match item {
            MetaItemInner::Lit(lit) => NormalizedArgument::Literal(lit.clone()),
            MetaItemInner::MetaItem(meta) => {
                let name = AttrName::of(&meta.path);
                match &meta.kind {
                    MetaItemKind::Word => NormalizedArgument::Word(name),
                    MetaItemKind::NameValue(lit) => NormalizedArgument::Pair(name, lit.clone()),
                    MetaItemKind::List(inner) => {
                        NormalizedArgument::List(name, normalize_list(inner))
                    }
                }
            }
        })
        .collect()
}

fn native_input_of(arguments: &[NormalizedArgument]) -> AttrInput {
    let mut input = AttrInput::default();
    for argument in arguments {
        match argument {
            NormalizedArgument::Word(name) => input.words.push(name.joined()),
            NormalizedArgument::Pair(name, lit) => {
                input.pairs.push((name.joined(), native_literal(lit)))
            }
            NormalizedArgument::List(name, inner) => {
                input.lists.push((name.joined(), native_input_of(inner)))
            }
            NormalizedArgument::Literal(lit) => input.args.push(native_literal(lit)),
        }
    }
    input
}

/// A literal as a registered native attribute is given it.
fn native_literal(lit: &Lit) -> AttrLit {
    match &lit.kind {
        // An attribute holds an `i64`: a literal above `i64::MAX` keeps its
        // 64 bits, as the `u64` it is.
        LitKind::Int(n) => AttrLit::Int(*n as i64),
        LitKind::Str(s) => AttrLit::Str(s.to_string()),
        LitKind::Bool(b) => AttrLit::Bool(*b),
        LitKind::Float(s) => AttrLit::Float(s.parse().unwrap_or(0.0)),
        LitKind::ByteStr(_) | LitKind::Err => AttrLit::Int(0),
    }
}

/// The pairs and plain literals of a list, as text. A name alone is a pair
/// with an empty value; a name with a list of its own is left out, as a
/// macro that needs one reads it from the item's syntax tree.
fn macro_arguments_of(arguments: &[NormalizedArgument]) -> MacroArguments {
    let mut given = MacroArguments::default();
    for argument in arguments {
        match argument {
            NormalizedArgument::Word(name) => given.pairs.push((name.joined(), String::new())),
            NormalizedArgument::Pair(name, lit) => {
                given.pairs.push((name.joined(), macro_text(lit)))
            }
            NormalizedArgument::List(..) => {}
            NormalizedArgument::Literal(lit) => given.literals.push(macro_text(lit)),
        }
    }
    given
}

/// A literal as a macro is given it: a string's contents, a number's
/// digits.
fn macro_text(lit: &Lit) -> String {
    match &lit.kind {
        LitKind::Str(s) => s.to_string(),
        LitKind::Int(n) => n.to_string(),
        LitKind::Float(s) => s.to_string(),
        LitKind::Bool(b) => b.to_string(),
        LitKind::ByteStr(_) | LitKind::Err => String::new(),
    }
}
