//! Printable descriptions of the types a native function takes and returns.
//!
//! A [`Signature`](crate::registry::Signature)'s shapes are what argument
//! marshaling checks against; types with no `Facet` shape of their own
//! ([`XurStr`](super::XurStr), [`Value`](crate::Value), [`Opt`](super::Opt),
//! ...) have none to give. A [`TypeDesc`] describes every parameter and the
//! return type for people instead: hovers, inlay hints and generated docs.
//! [`Registry::type_desc_name`](crate::Registry::type_desc_name) prints one.

use facet::Shape;
use xur_resolve::NativeTypeId;

/// What a parameter or return type is, for display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypeDesc {
    /// A `Facet` type, named through the registry (registered types by their
    /// xur name, `String` as `str`, generics kept).
    Shape(&'static Shape),
    /// A xur type with no shape: `str`, `bytes`, `list`, `ptr`, `any`.
    Name(&'static str),
    /// A generic xur type such as `Option<T>` or `Result<T, str>`.
    Generic(&'static str, Vec<TypeDesc>),
    /// One of several types, as `A | B` (a [`OneOf`](super::OneOf) argument).
    Union(Vec<TypeDesc>),
    /// A named union (a [`one_of!`](crate::one_of) enum): shown by its name
    /// when it has more than a few options, so long unions stay readable.
    Alias(&'static str, Vec<TypeDesc>),
    /// A tuple, `(A, B)`.
    Tuple(Vec<TypeDesc>),
    /// A callback type, `fn(A, B) -> R` (a [`XurFn`](super::XurFn) argument).
    Fn {
        /// The parameters the callback is called with.
        params: Vec<TypeDesc>,
        /// What the callback returns.
        ret: Box<TypeDesc>,
    },
    /// A function taking any arguments and returning `ret` (`fn(..) -> R`),
    /// or any function at all when `ret` is [`TypeDesc::Unknown`] (`fn`).
    Callback { ret: Box<TypeDesc> },
    /// A registered type with xur type arguments its Rust type doesn't
    /// carry, as `Cell<T>`.
    Applied(Box<TypeDesc>, Vec<TypeDesc>),
    /// A type registered without a Rust type of its own, as a
    /// [`repr_enum`](crate::registry::ModuleBuilder::repr_enum_type).
    Native(NativeTypeId),
    /// A type parameter: `T` (a receiver's element, a value the call
    /// chooses), `U`, `K` (a map's key) or `V` (a map's value).
    Param(&'static str),
    /// Never returns, `!` (a function that always raises).
    Never,
    /// Not known.
    Unknown,
}

impl TypeDesc {
    /// The description of a type with an optional shape: the shape when
    /// there is one, otherwise [`TypeDesc::Unknown`].
    pub fn of_shape(shape: Option<&'static Shape>) -> Self {
        shape.map_or(Self::Unknown, Self::Shape)
    }

    /// `str`, which most string arguments are taken as ([`XurStr`](super::XurStr)).
    pub const STR: Self = Self::Name("str");
    /// Any value.
    pub const ANY: Self = Self::Name("any");
    /// Any integer.
    pub const INT: Self = Self::Name("int");
    /// Any float.
    pub const FLOAT: Self = Self::Name("float");
    pub const BYTES: Self = Self::Name("bytes");
    pub const PTR: Self = Self::Name("ptr");
    pub const RECORD: Self = Self::Name("record");
    pub const MODULE: Self = Self::Name("module");
    /// A type used as a value.
    pub const TYPE: Self = Self::Name("type");
    pub const UNIT: Self = Self::Tuple(Vec::new());
    /// A callback's own arguments, as a tuple: what a callback that rewrites
    /// its arguments returns (`fn(..) -> (..)`).
    pub const ARGS: Self = Self::Name("(..)");
    pub const NEVER: Self = Self::Never;
    pub const T: Self = Self::Param("T");
    pub const U: Self = Self::Param("U");
    pub const K: Self = Self::Param("K");
    pub const V: Self = Self::Param("V");

    /// `[elem]`.
    pub fn list(elem: TypeDesc) -> Self {
        Self::Generic("list", vec![elem])
    }

    /// `map<key, value>`.
    pub fn map(key: TypeDesc, value: TypeDesc) -> Self {
        Self::Generic("map", vec![key, value])
    }

    /// `Option<some>`.
    pub fn option(some: TypeDesc) -> Self {
        Self::Generic("Option", vec![some])
    }

    /// `Result<ok, err>`.
    pub fn result(ok: TypeDesc, err: TypeDesc) -> Self {
        Self::Generic("Result", vec![ok, err])
    }

    /// `(a, b, ..)`.
    pub fn tuple(items: impl IntoIterator<Item = TypeDesc>) -> Self {
        Self::Tuple(items.into_iter().collect())
    }

    /// `a | b | ..`: any one of `options`.
    pub fn union(options: impl IntoIterator<Item = TypeDesc>) -> Self {
        Self::Union(options.into_iter().collect())
    }

    /// `fn(params) -> ret`.
    pub fn func(params: impl IntoIterator<Item = TypeDesc>, ret: TypeDesc) -> Self {
        Self::Fn {
            params: params.into_iter().collect(),
            ret: Box::new(ret),
        }
    }

    /// `fn(..) -> ret`: a function taking any arguments.
    pub fn callback(ret: TypeDesc) -> Self {
        Self::Callback { ret: Box::new(ret) }
    }

    /// This registered type with xur type arguments its Rust type doesn't
    /// carry: `TypeDesc::of::<Cell>().with_args([TypeDesc::T])` is `Cell<T>`.
    pub fn with_args(self, args: impl IntoIterator<Item = TypeDesc>) -> Self {
        Self::Applied(Box::new(self), args.into_iter().collect())
    }
}
