//! Signatures for raw functions, which work on Xur values directly and so
//! have no Rust types to describe them: what they take and return, for
//! hovers, inlay hints and generated docs.

use facet::Facet;
use xur_span::SpecialIdent;

use super::builder::{BuiltinBuilder, ModuleBuilder, ReturnHint, TypeBuilder, XurType};
use super::{Context, NativeFn};
use crate::marshal::TypeDesc;
use crate::{RunResult, Value};

/// A raw function's parameters and return type, as documented.
#[derive(Debug, Clone, Default)]
pub struct RawSig {
    pub params: Vec<RawParam>,
    /// `None` for `()`.
    pub ret: Option<TypeDesc>,
    /// What the LSP infers the result to be, when `ret` isn't a shape it can
    /// read (`list<T>` from a list: [`XurType::List`] of `Param(0)`).
    pub lsp: Option<XurType>,
    /// Set by [`appends_item`](Self::appends_item).
    pub appends_item: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawParam {
    pub name: &'static str,
    pub ty: TypeDesc,
    /// May be left out (trailing parameters only).
    pub optional: bool,
    /// Takes any number of further arguments (the last parameter only).
    pub rest: bool,
}

impl RawSig {
    /// No parameters, returning `()`.
    pub fn new() -> Self {
        Self::default()
    }

    /// A required parameter.
    pub fn param(self, name: &'static str, ty: impl Into<TypeDesc>) -> Self {
        self.push(name, ty.into(), false, false)
    }

    /// A trailing parameter that may be left out.
    pub fn optional(self, name: &'static str, ty: impl Into<TypeDesc>) -> Self {
        self.push(name, ty.into(), true, false)
    }

    /// Any number of further arguments, each of type `ty`.
    pub fn rest(self, name: &'static str, ty: impl Into<TypeDesc>) -> Self {
        self.push(name, ty.into(), true, true)
    }

    /// The return type.
    pub fn returns(mut self, ty: impl Into<TypeDesc>) -> Self {
        self.ret = Some(ty.into());
        self
    }

    /// The return type as the LSP should infer it.
    pub fn lsp(mut self, ty: XurType) -> Self {
        self.lsp = Some(ty);
        self
    }

    /// Says that this method of a list does nothing but check its one
    /// argument with [`Context::admit`] and add it to the end of the list, so
    /// compiled code may add an item that needs no check without calling it.
    pub fn appends_item(mut self) -> Self {
        self.appends_item = true;
        self
    }

    fn push(mut self, name: &'static str, ty: TypeDesc, optional: bool, rest: bool) -> Self {
        self.params.push(RawParam {
            name,
            ty,
            optional,
            rest,
        });
        self
    }

    fn names(&self) -> Vec<String> {
        self.params.iter().map(|p| p.name.to_string()).collect()
    }
}

impl TypeDesc {
    /// The type `T`, named as the registry names it.
    pub fn of<T: Facet<'static>>() -> Self {
        TypeDesc::Shape(T::SHAPE)
    }
}

impl RawSig {
    /// What the LSP infers a call to return: the explicit hint, or else what
    /// it can read from the documented return type.
    fn return_hint(&self) -> Option<ReturnHint> {
        match (self.lsp, &self.ret) {
            (Some(xur), _) => Some(ReturnHint::Xur(xur)),
            (None, Some(TypeDesc::Shape(shape))) => Some(ReturnHint::Shape(shape)),
            (None, Some(TypeDesc::Name(name))) => Some(ReturnHint::Xur(XurType::Named(name, &[]))),
            (None, None) => Some(ReturnHint::Xur(XurType::UNIT)),
            _ => None,
        }
    }
}

impl NativeFn {
    /// A raw function documented by `sig`, with `param_names` as hovers list
    /// them (the receiver included, for a method).
    fn described(
        name: &str,
        param_names: Vec<String>,
        sig: RawSig,
        call: impl Fn(&mut dyn Context, &[Value]) -> RunResult<Value> + Send + Sync + 'static,
    ) -> Self {
        let mut function = NativeFn::new(name, None, param_names, Box::new(call));
        function.return_hint = sig.return_hint();
        function.raw_sig = Some(sig);
        function
    }
}

impl ModuleBuilder<'_> {
    /// A raw function (see [`raw_function`](Self::raw_function)) with its
    /// signature, for hovers and docs.
    pub fn raw_function_sig(
        &mut self,
        name: &str,
        sig: RawSig,
        f: impl Fn(&mut dyn Context, &[Value]) -> RunResult<Value> + Send + Sync + 'static,
    ) -> &mut Self {
        self.add(NativeFn::described(name, sig.names(), sig, f))
    }
}

impl<T: Facet<'static> + 'static> TypeBuilder<'_, T> {
    /// A raw method, the object first in `args`, with its signature (not
    /// counting the object).
    pub fn raw_method_sig(
        &mut self,
        name: &str,
        sig: RawSig,
        f: impl Fn(&mut dyn Context, &[Value]) -> RunResult<Value> + Send + Sync + 'static,
    ) -> &mut Self {
        let names = std::iter::once(SpecialIdent::SelfValue.as_ref().to_string())
            .chain(sig.names())
            .collect();
        self.add_fn(NativeFn::described(name, names, sig, f))
    }

    /// A raw associated function, `Type::name(..)`, with its signature.
    pub fn raw_function_sig(
        &mut self,
        name: &str,
        sig: RawSig,
        f: impl Fn(&mut dyn Context, &[Value]) -> RunResult<Value> + Send + Sync + 'static,
    ) -> &mut Self {
        self.add_fn(NativeFn::described(name, sig.names(), sig, f))
    }
}

impl BuiltinBuilder<'_> {
    /// A raw method, the receiver first in `args`, with its signature (not
    /// counting the receiver).
    pub fn raw_method_sig(
        &mut self,
        name: &str,
        sig: RawSig,
        f: impl Fn(&mut dyn Context, &[Value]) -> RunResult<Value> + Send + Sync + 'static,
    ) -> &mut Self {
        self.add_fn(NativeFn::described(name, sig.names(), sig, f))
    }
}
