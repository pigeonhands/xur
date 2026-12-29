//! What native code can learn about Xur types at runtime, for `std::reflect`.

use xur_ast::Attribute;
use xur_resolve::{DefId, RtType};
use xur_span::Symbol;

/// A type as native code sees it: a type argument, as in `layout::<T>()`,
/// or the written type of a field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeRef {
    /// How the type was written, resolved: `u32`, `Point`, `[u8]`, or `_`
    /// if unknown.
    pub name: String,
    /// The struct, enum or native type it names, if any.
    pub def: Option<DefId>,
    /// The full structured type when known — e.g. a turbofish `fn(A) -> B`,
    /// a tuple or `*T`. `None` for a `TypeRef` built without structural
    /// information (such as one inferred from a runtime value).
    pub ty: Option<RtType>,
}

impl TypeRef {
    /// A type with a name only, such as a primitive.
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            def: None,
            ty: None,
        }
    }

    /// `@`: record mode — values are coerced to records, and `T::new()`
    /// creates an empty record.
    pub fn record() -> Self {
        Self {
            name: "@".to_owned(),
            def: None,
            ty: None,
        }
    }

    pub fn is_record(&self) -> bool {
        self.name == "@" && self.def.is_none()
    }

    /// The full structured type, if it was carried through (e.g. from a
    /// turbofish type argument).
    pub fn structured(&self) -> Option<&RtType> {
        self.ty.as_ref()
    }

    /// If this names a function type `fn(A, B) -> C`, its parameter types
    /// and return type.
    pub fn fn_signature(&self) -> Option<(&[RtType], &RtType)> {
        match &self.ty {
            Some(RtType::Fn { params, ret }) => Some((params, ret)),
            _ => None,
        }
    }
}

/// A struct or enum variant defined in Xur.
#[derive(Debug, Clone)]
pub struct AdtInfo {
    /// Its path, e.g. `Point` or `Shape::Circle`.
    pub name: String,
    /// The constructor of its values.
    pub ctor: DefId,
    /// Whether it is a variant of an enum, rather than a struct.
    pub is_variant: bool,
    /// The attributes written on it, such as `#[repr(C)]`.
    pub attrs: Vec<Attribute>,
    /// Its fields, in declaration order.
    pub fields: Vec<FieldInfo>,
}

#[derive(Debug, Clone)]
pub struct FieldInfo {
    /// `None` for the fields of tuple structs and variants.
    pub name: Option<Symbol>,
    pub ty: TypeRef,
    /// The attributes written on the field.
    pub attrs: Vec<Attribute>,
}

impl AdtInfo {
    /// The names of the fields, or their numbers for a tuple struct.
    pub fn field_names(&self) -> Vec<String> {
        self.fields
            .iter()
            .enumerate()
            .map(|(index, field)| match field.name {
                Some(name) => name.to_string(),
                None => index.to_string(),
            })
            .collect()
    }
}

/// Reflection data for a function, closure, or constructor.
#[derive(Debug, Clone)]
pub struct FnInfo {
    pub name: String,
    pub param_count: usize,
    pub param_names: Vec<Option<String>>,
    pub param_types: Vec<Option<RtType>>,
    pub return_type: Option<RtType>,
    /// The definition this value resolves to, when it has one (a named
    /// function or a constructor); `None` for a closure or a native callback.
    /// It is the handle [`Context::fn_callees`](crate::Context::fn_callees)
    /// takes to read the function's static call graph.
    pub def: Option<DefId>,
}

/// How one call site inside a function dispatches, as
/// [`Context::fn_callees`](crate::Context::fn_callees) reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FnCallKind {
    /// A direct call to a statically-known function (`f(x)`), named by `def`.
    Direct,
    /// A method call dispatched on a receiver at runtime (`x.m()`), or through
    /// a type parameter; named only by `method`.
    Method,
    /// A call through a function value not known statically (`g()` where `g`
    /// is a variable or an expression). The target has no name here.
    Dynamic,
}

/// One call site inside a function body, from
/// [`Context::fn_callees`](crate::Context::fn_callees): the static call graph,
/// in body order.
#[derive(Debug, Clone)]
pub struct FnCall {
    /// The target's name: a function path for [`Direct`](FnCallKind::Direct), a
    /// method name for [`Method`](FnCallKind::Method), empty for
    /// [`Dynamic`](FnCallKind::Dynamic).
    pub name: String,
    /// The definition called, for a [`Direct`](FnCallKind::Direct) call; `None`
    /// otherwise.
    pub def: Option<DefId>,
    pub kind: FnCallKind,
}
