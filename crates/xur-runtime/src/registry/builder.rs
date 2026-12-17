use std::collections::HashMap;
use std::marker::PhantomData;

use facet::{Facet, Shape};
use xur_resolve::{NativeFnId, NativeTypeId};
use xur_span::Symbol;

use super::hooks::TypeHooks;
use super::into_native::{
    IntoBuiltinMethod, IntoBuiltinMethodMut, IntoNativeFn, IntoNativeMethod, IntoNativeMethodMut,
};
use super::{CallFn, Context, NativeType, Registry, Signature};
use crate::{BuiltinType, RunResult, Value};
use xur_resolve::{NativeVariantDecl, NativeVariantKind};

/// A type whose static [`Shape`] can serve as a return-type hint for the LSP.
///
/// Blanket-implemented for every [`Facet`] type. Implement manually for
/// xur-only runtime types that have no Rust equivalent (see [`XurPtr`]).
pub trait Returns {
    const RET: &'static Shape;
}

impl<T: Facet<'static>> Returns for T {
    const RET: &'static Shape = T::SHAPE;
}

/// Runtime-only xur types that have no Facet equivalent. Use with the
/// An element type for compound return-type hints.
#[derive(Clone, Copy)]
pub enum ElemHint {
    /// A Facet shape, introspectable for generics.
    Shape(&'static Shape),
    /// A type name for primitives that have no Facet representation (e.g. `type`).
    Name(&'static str),
    /// The nth type parameter of the receiver (e.g. element type of a list).
    Param(u8),
}

/// `_xur` builder methods to annotate return types for the LSP.
#[derive(Clone, Copy)]
pub enum XurType {
    /// Pointer with optional pointee type, displayed as `*T` or `ptr`.
    Ptr(Option<&'static Shape>),
    /// List with optional element type, displayed as `list` or `list[T]`.
    List(Option<ElemHint>),
    /// Map with optional key/value types, displayed as `map` or `map<K, V>`.
    Map(Option<&'static Shape>, Option<&'static Shape>),
    /// A named type with generic type parameters, e.g. `Result<module, str>`.
    Named(&'static str, &'static [ElemHint]),
    Record,
    Module,
    Unit,
}

impl XurType {
    pub const PTR: Self = Self::Ptr(None);
    pub const LIST: Self = Self::List(None);
    pub const MAP: Self = Self::Map(None, None);
    pub const UNIT: Self = Self::Unit;

    pub fn ptr<T: Facet<'static>>() -> Self {
        Self::Ptr(Some(T::SHAPE))
    }
    pub fn list<T: Facet<'static>>() -> Self {
        Self::List(Some(ElemHint::Shape(T::SHAPE)))
    }
    pub fn list_named(name: &'static str) -> Self {
        Self::List(Some(ElemHint::Name(name)))
    }
    pub fn map<K: Facet<'static>, V: Facet<'static>>() -> Self {
        Self::Map(Some(K::SHAPE), Some(V::SHAPE))
    }
    pub fn map_keys<K: Facet<'static>>() -> Self {
        Self::Map(Some(K::SHAPE), None)
    }
    pub fn map_values<V: Facet<'static>>() -> Self {
        Self::Map(None, Some(V::SHAPE))
    }
}

/// A return-type hint stored on a raw function: either a Facet [`Shape`]
/// (introspectable for generics) or an [`XurType`] name.
#[derive(Clone, Copy)]
pub enum ReturnHint {
    Shape(&'static Shape),
    Xur(XurType),
}

/// Adds items to one module of a [`Registry`].
pub struct ModuleBuilder<'r> {
    registry: &'r Registry,
    pub(super) module: usize,
}

impl<'r> ModuleBuilder<'r> {
    pub(super) fn new(registry: &'r Registry, module: usize) -> Self {
        Self { registry, module }
    }

    /// The registry being filled in.
    pub fn registry(&self) -> &'r Registry {
        self.registry
    }

    /// The submodule `name` of this module, created if needed. A lazy
    /// module can fill in submodules as well as itself.
    pub fn submodule(&self, name: &str) -> ModuleBuilder<'r> {
        let parent = self.module;
        let module = self
            .registry
            .with_inner(|inner| inner.child(Some(parent), name));
        ModuleBuilder::new(self.registry, module)
    }
}

impl ModuleBuilder<'_> {
    /// Registers a compile-time macro expander in this module. Items with
    /// `#[name(...)]` attributes are expanded before name resolution.
    pub fn register_macro(
        &mut self,
        name: &str,
        expander: impl xur_resolve::macros::MacroExpander + 'static,
    ) -> &mut Self {
        self.registry.with_inner(|inner| {
            inner.modules[self.module]
                .macros
                .insert(name.to_owned(), std::sync::Arc::new(expander));
        });
        self
    }

    /// Registers an attribute whose arguments parse into `T` (a
    /// `#[derive(Facet)]` type authored to match its syntax). After
    /// resolution the parsed value is queryable via
    /// `resolutions.attribute::<T>(target, name)`.
    pub fn register_attribute<T>(
        &mut self,
        name: &str,
        kind: xur_resolve::AttributeKind,
    ) -> &mut Self
    where
        T: Facet<'static> + Send + Sync,
    {
        let spec = super::attribute::spec::<T>(kind);
        self.registry.with_inner(|inner| {
            inner.modules[self.module]
                .attributes
                .insert(name.to_owned(), spec);
        });
        self
    }

    /// Registers a Rust function or closure whose argument and return
    /// types implement [`Facet`].
    pub fn function<Marker>(&mut self, name: &str, f: impl IntoNativeFn<Marker>) -> &mut Self {
        let (signature, call) = f.into_native();
        self.add_module_fn(name, Some(signature), Vec::new(), call, None)
    }

    /// Like [`function`](Self::function), with explicit parameter names for
    /// LSP hover and inlay hints.
    pub fn named_function<Marker>(
        &mut self,
        name: &str,
        params: &[&str],
        f: impl IntoNativeFn<Marker>,
    ) -> &mut Self {
        let (signature, call) = f.into_native();
        let names = params.iter().map(|s| s.to_string()).collect();
        self.add_module_fn(name, Some(signature), names, call, None)
    }

    /// Registers a function that works on Xur values directly and can use
    /// the running program through its [`Context`].
    pub fn raw_function(
        &mut self,
        name: &str,
        f: impl Fn(&mut dyn Context, &[Value]) -> RunResult<Value> + Send + Sync + 'static,
    ) -> &mut Self {
        self.add_module_fn(name, None, Vec::new(), Box::new(f), None)
    }

    /// Like [`raw_function`](Self::raw_function), declaring the return type
    /// for LSP inlay hints.
    pub fn raw_function_returns<R: Returns>(
        &mut self,
        name: &str,
        f: impl Fn(&mut dyn Context, &[Value]) -> RunResult<Value> + Send + Sync + 'static,
    ) -> &mut Self {
        self.add_module_fn(
            name,
            None,
            Vec::new(),
            Box::new(f),
            Some(ReturnHint::Shape(R::RET)),
        )
    }

    /// Like [`raw_function_returns`](Self::raw_function_returns) for
    /// xur-internal types that have no Facet equivalent.
    pub fn raw_function_returns_xur(
        &mut self,
        name: &str,
        ret: XurType,
        f: impl Fn(&mut dyn Context, &[Value]) -> RunResult<Value> + Send + Sync + 'static,
    ) -> &mut Self {
        self.add_module_fn(
            name,
            None,
            Vec::new(),
            Box::new(f),
            Some(ReturnHint::Xur(ret)),
        )
    }

    /// Like [`raw_function`](Self::raw_function), with explicit parameter
    /// names for LSP hover and inlay hints.
    pub fn named_raw_function(
        &mut self,
        name: &str,
        params: &[&str],
        f: impl Fn(&mut dyn Context, &[Value]) -> RunResult<Value> + Send + Sync + 'static,
    ) -> &mut Self {
        let names = params.iter().map(|s| s.to_string()).collect();
        self.add_module_fn(name, None, names, Box::new(f), None)
    }

    /// Like [`named_raw_function`](Self::named_raw_function), declaring the
    /// return type for LSP inlay hints.
    pub fn named_raw_function_returns<R: Returns>(
        &mut self,
        name: &str,
        params: &[&str],
        f: impl Fn(&mut dyn Context, &[Value]) -> RunResult<Value> + Send + Sync + 'static,
    ) -> &mut Self {
        let names = params.iter().map(|s| s.to_string()).collect();
        self.add_module_fn(
            name,
            None,
            names,
            Box::new(f),
            Some(ReturnHint::Shape(R::RET)),
        )
    }

    /// Like [`named_raw_function_returns`](Self::named_raw_function_returns)
    /// for xur-internal types that have no Facet equivalent.
    pub fn named_raw_function_returns_xur(
        &mut self,
        name: &str,
        params: &[&str],
        ret: XurType,
        f: impl Fn(&mut dyn Context, &[Value]) -> RunResult<Value> + Send + Sync + 'static,
    ) -> &mut Self {
        let names = params.iter().map(|s| s.to_string()).collect();
        self.add_module_fn(name, None, names, Box::new(f), Some(ReturnHint::Xur(ret)))
    }

    pub(super) fn add_raw(
        &mut self,
        name: &str,
        names: Vec<String>,
        call: Box<CallFn>,
    ) -> NativeFnId {
        let decl = self.registry.add_fn(name, None, names, call);
        let id = decl.id;
        let module = self.module;
        self.registry
            .with_inner(|inner| inner.modules[module].functions.push(decl));
        id
    }

    fn add_module_fn(
        &mut self,
        name: &str,
        signature: Option<Signature>,
        names: Vec<String>,
        call: Box<CallFn>,
        return_hint: Option<ReturnHint>,
    ) -> &mut Self {
        let decl = self.registry.add_fn(name, signature, names, call);
        if let Some(hint) = return_hint {
            self.registry.set_return_hint(decl.id, hint);
        }
        let module = self.module;
        self.registry
            .with_inner(|inner| inner.modules[module].functions.push(decl));
        self
    }

    /// Registers the type with facet shape `shape` as `name`, without its Rust
    /// type: values of it passed to Xur use the record layout but are **tagged
    /// with this concrete type** ([`Record::ty`](crate::value::Record::ty)), so
    /// they are nominally typechecked and display with its name — not the
    /// untyped `record` primitive. For registering every type reachable from
    /// some shape, such as a library's. Returns `&mut Self` so calls can be
    /// chained; use [`shape_ty`](Self::shape_ty) when the Xur name is the type's own.
    pub fn shape_type(&mut self, name: &str, shape: &'static Shape) -> &mut Self {
        let module = self.module;
        self.registry.with_inner(|inner| {
            let id = NativeTypeId(inner.types.len() as u32);
            inner.types.push(NativeType {
                name: name.to_owned(),
                shape,
                functions: Vec::new(),
                by_name: HashMap::new(),
                hooks: None,
                explicit_variants: None,
            });
            inner.modules[module].types.push(id);
        });
        self
    }

    /// Registers type `T` by its facet shape under its own type name — the
    /// shape sibling of [`ty`](Self::ty): `ty` registers an opaque native
    /// object (holding the Rust value, with methods), whereas this registers a
    /// reflected record/enum (scripts construct and match it, no methods), the
    /// common case of [`shape_type`](Self::shape_type) where the Xur name
    /// matches the Rust type. Use `shape_type` to register under a different name.
    pub fn shape_ty<T: Facet<'static>>(&mut self) -> &mut Self {
        self.shape_type(T::SHAPE.type_identifier, T::SHAPE)
    }

    /// Registers a `#[repr(inttype)]` enum whose variants are integer
    /// constants. Each `(name, value)` pair becomes a unit variant that
    /// lowers to `Const(Int(value))`.
    pub fn repr_enum(&mut self, name: &str, variants: &[(&str, i64)]) -> &mut Self {
        let module = self.module;
        let variant_decls: Vec<NativeVariantDecl> = variants
            .iter()
            .map(|(vname, value)| NativeVariantDecl {
                name: vname.to_string(),
                kind: NativeVariantKind::Unit,
                repr_value: Some(*value),
            })
            .collect();
        self.registry.with_inner(|inner| {
            let id = NativeTypeId(inner.types.len() as u32);
            inner.types.push(NativeType {
                name: name.to_owned(),
                shape: <()>::SHAPE,
                functions: Vec::new(),
                by_name: HashMap::new(),
                hooks: None,
                explicit_variants: Some(variant_decls),
            });
            inner.modules[module].types.push(id);
        });
        self
    }

    /// Returns a [`TypeBuilder`] for a type `T` that was already registered
    /// (by this or another module's [`ty`](Self::ty)). Use it to add methods
    /// to a shared type from a different module. Panics if `T` has not been
    /// registered yet.
    pub fn ty_existing<T: Facet<'static> + Clone + Send + 'static>(
        &mut self,
    ) -> TypeBuilder<'_, T> {
        let id = self
            .registry
            .type_of_shape(T::SHAPE)
            .expect("ty_existing: type not registered");
        TypeBuilder {
            registry: self.registry,
            ty: id,
            _ty: PhantomData,
        }
    }

    /// Returns a [`TypeBuilder`] for a **reflected record** type `T` already
    /// registered by shape — via [`shape_ty`](Self::shape_ty),
    /// [`shape_type`](Self::shape_type), or the reflection walk. Unlike
    /// [`ty_existing`](Self::ty_existing), which finds a native-object
    /// registration, this finds the transparent record registration, so you can
    /// attach `.method`s to a walk-registered reflected type: the receiver is
    /// rebuilt from the record's fields via `from_value` on each call (so the
    /// methods are value→value transforms, and `T` must round-trip through its
    /// shape). Panics if `T` has no record registration.
    pub fn shape_ty_existing<T: Facet<'static> + Clone + Send + 'static>(
        &mut self,
    ) -> TypeBuilder<'_, T> {
        let id = self
            .registry
            .record_type_of_shape(T::SHAPE)
            .expect("shape_ty_existing: reflected type not registered");
        TypeBuilder {
            registry: self.registry,
            ty: id,
            _ty: PhantomData,
        }
    }

    /// Registers the Rust type `T` as a native object under its own type name
    /// — the common case of [`ty_named`](Self::ty_named) where the Xur name
    /// matches the Rust type. Use `ty_named` to register under a different name.
    pub fn ty<T: Facet<'static> + Clone + Send + 'static>(&mut self) -> TypeBuilder<'_, T> {
        self.ty_named(T::SHAPE.type_identifier)
    }

    /// Registers the Rust type `T` as `name`. Values of `T` passed to Xur
    /// become native objects holding the Rust value (opaque, with methods),
    /// unlike [`shape_ty`](Self::shape_ty) which registers a transparent
    /// reflected type. See [`ty`](Self::ty) for the auto-named shorthand.
    pub fn ty_named<T: Facet<'static> + Clone + Send + 'static>(
        &mut self,
        name: &str,
    ) -> TypeBuilder<'_, T> {
        let module = self.module;
        let id = self.registry.with_inner(|inner| {
            let id = NativeTypeId(inner.types.len() as u32);
            inner.types.push(NativeType {
                name: name.to_owned(),
                shape: T::SHAPE,
                functions: Vec::new(),
                by_name: HashMap::new(),
                hooks: Some(TypeHooks::new::<T>()),
                explicit_variants: None,
            });
            inner.modules[module].types.push(id);
            id
        });
        TypeBuilder {
            registry: self.registry,
            ty: id,
            _ty: PhantomData,
        }
    }

    /// Registers the Rust type `T` as `name` without requiring `Clone`, for
    /// a type that borrows memory kept alive beside it (see
    /// [`Registry::borrowing_object`]). Its fields and methods work, but it
    /// cannot be cloned into another value or rebuilt from Xur.
    pub fn ty_borrowing<T: Facet<'static> + Send + 'static>(
        &mut self,
        name: &str,
    ) -> TypeBuilder<'_, T> {
        let module = self.module;
        let id = self.registry.with_inner(|inner| {
            let id = NativeTypeId(inner.types.len() as u32);
            inner.types.push(NativeType {
                name: name.to_owned(),
                shape: T::SHAPE,
                functions: Vec::new(),
                by_name: HashMap::new(),
                hooks: Some(TypeHooks::borrowing::<T>()),
                explicit_variants: None,
            });
            inner.modules[module].types.push(id);
            id
        });
        TypeBuilder {
            registry: self.registry,
            ty: id,
            _ty: PhantomData,
        }
    }
}

/// Adds functions to the registered native type `T`.
pub struct TypeBuilder<'r, T> {
    registry: &'r Registry,
    ty: NativeTypeId,
    _ty: PhantomData<T>,
}

impl<T: Facet<'static> + 'static> TypeBuilder<'_, T> {
    /// Registers the associated function `Type::name`. If its first
    /// parameter is `T` it can also be called as a method, on a copy.
    pub fn function<Marker>(&mut self, name: &str, f: impl IntoNativeFn<Marker>) -> &mut Self {
        let (signature, call) = f.into_native();
        self.add(name, Some(signature), Vec::new(), call, None)
    }

    /// Registers a function working on Xur values directly, with the
    /// object first when called as a method. For methods taking or
    /// returning arbitrary Xur values, like a channel's `send`.
    pub fn raw_function(
        &mut self,
        name: &str,
        f: impl Fn(&mut dyn Context, &[Value]) -> RunResult<Value> + Send + Sync + 'static,
    ) -> &mut Self {
        self.add(name, None, Vec::new(), Box::new(f), None)
    }

    /// Like [`raw_function`](Self::raw_function), declaring the return type
    /// for LSP inlay hints.
    pub fn raw_function_returns<R: Returns>(
        &mut self,
        name: &str,
        f: impl Fn(&mut dyn Context, &[Value]) -> RunResult<Value> + Send + Sync + 'static,
    ) -> &mut Self {
        self.add(
            name,
            None,
            Vec::new(),
            Box::new(f),
            Some(ReturnHint::Shape(R::RET)),
        )
    }

    /// Like [`raw_function_returns`](Self::raw_function_returns) for
    /// xur-internal types that have no Facet equivalent.
    pub fn raw_function_returns_xur(
        &mut self,
        name: &str,
        ret: XurType,
        f: impl Fn(&mut dyn Context, &[Value]) -> RunResult<Value> + Send + Sync + 'static,
    ) -> &mut Self {
        self.add(
            name,
            None,
            Vec::new(),
            Box::new(f),
            Some(ReturnHint::Xur(ret)),
        )
    }

    /// Registers a method taking `&self`: `value.name(args)` in Xur.
    pub fn method<Marker>(&mut self, name: &str, f: impl IntoNativeMethod<T, Marker>) -> &mut Self {
        let (signature, call) = f.into_native();
        self.add(name, Some(signature), Vec::new(), call, None)
    }

    /// Registers a method taking `&mut self`, which changes the object in
    /// place.
    pub fn method_mut<Marker>(
        &mut self,
        name: &str,
        f: impl IntoNativeMethodMut<T, Marker>,
    ) -> &mut Self {
        let (signature, call) = f.into_native();
        self.add(name, Some(signature), Vec::new(), call, None)
    }

    /// Like [`function`](Self::function), naming the parameters for hovers
    /// and docs.
    pub fn named_function<Marker>(
        &mut self,
        name: &str,
        params: &[&str],
        f: impl IntoNativeFn<Marker>,
    ) -> &mut Self {
        let (signature, call) = f.into_native();
        self.add(name, Some(signature), owned(params), call, None)
    }

    /// Like [`method`](Self::method), naming the parameters after the
    /// receiver for hovers and docs.
    pub fn named_method<Marker>(
        &mut self,
        name: &str,
        params: &[&str],
        f: impl IntoNativeMethod<T, Marker>,
    ) -> &mut Self {
        let (signature, call) = f.into_native();
        self.add(name, Some(signature), with_self(params), call, None)
    }

    /// Like [`method_mut`](Self::method_mut), naming the parameters after
    /// the receiver for hovers and docs.
    pub fn named_method_mut<Marker>(
        &mut self,
        name: &str,
        params: &[&str],
        f: impl IntoNativeMethodMut<T, Marker>,
    ) -> &mut Self {
        let (signature, call) = f.into_native();
        self.add(name, Some(signature), with_self(params), call, None)
    }

    /// The registry being filled in.
    pub fn registry(&self) -> &Registry {
        self.registry
    }

    pub(super) fn add_raw(
        &mut self,
        name: &str,
        names: Vec<String>,
        call: Box<CallFn>,
    ) -> NativeFnId {
        let decl = self.registry.add_fn(name, None, names, call);
        let id = decl.id;
        let ty = self.ty;
        self.registry
            .with_inner(|inner| inner.add_type_fn(ty, decl));
        id
    }

    fn add(
        &mut self,
        name: &str,
        signature: Option<Signature>,
        param_names: Vec<String>,
        call: Box<CallFn>,
        return_hint: Option<ReturnHint>,
    ) -> &mut Self {
        let decl = self.registry.add_fn(name, signature, param_names, call);
        if let Some(hint) = return_hint {
            self.registry.set_return_hint(decl.id, hint);
        }
        let ty = self.ty;
        self.registry
            .with_inner(|inner| inner.add_type_fn(ty, decl));
        self
    }
}

/// Adds methods to a built-in type, like `list` or `str`.
pub struct BuiltinBuilder<'r> {
    registry: &'r Registry,
    ty: BuiltinType,
}

impl<'r> BuiltinBuilder<'r> {
    pub(super) fn new(registry: &'r Registry, ty: BuiltinType) -> Self {
        Self { registry, ty }
    }

    /// Registers a method as a Rust function taking the receiver, converted,
    /// first: `|s: String| s.to_uppercase()` for `"a".to_upper()`.
    ///
    /// **Note:** this clones the receiver out of its `Value` wrapper. For
    /// builtin types backed by `Arc<Mutex<..>>` (bytes, list), prefer
    /// [`method`](Self::method) which borrows in place.
    pub fn function<Marker>(&mut self, name: &str, f: impl IntoNativeFn<Marker>) -> &mut Self {
        let (signature, call) = f.into_native();
        self.add(name, Some(signature), Vec::new(), call, None)
    }

    /// Registers a method that borrows the receiver without cloning:
    /// `|bytes: &[u8], i: i64| -> Option<i64>`.
    ///
    /// `Recv` is `[u8]` for bytes or `str` for strings — any type that
    /// implements [`BuiltinRecv`].
    pub fn method<Recv: ?Sized + 'static, Marker>(
        &mut self,
        name: &str,
        f: impl IntoBuiltinMethod<Recv, Marker>,
    ) -> &mut Self {
        let (signature, call) = f.into_native();
        self.add(name, Some(signature), Vec::new(), call, None)
    }

    /// Like [`method`](Self::method) but borrows mutably:
    /// `|bytes: &mut Vec<u8>, val: i64| { bytes.push(val as u8); }`.
    pub fn method_mut<Recv: 'static, Marker>(
        &mut self,
        name: &str,
        f: impl IntoBuiltinMethodMut<Recv, Marker>,
    ) -> &mut Self {
        let (signature, call) = f.into_native();
        self.add(name, Some(signature), Vec::new(), call, None)
    }

    /// Registers a method working on Xur values directly, with the receiver
    /// first; needed to change a list in place.
    pub fn raw_function(
        &mut self,
        name: &str,
        f: impl Fn(&mut dyn Context, &[Value]) -> RunResult<Value> + Send + Sync + 'static,
    ) -> &mut Self {
        self.add(name, None, Vec::new(), Box::new(f), None)
    }

    /// Like [`raw_function`](Self::raw_function), declaring the return type
    /// for LSP inlay hints.
    pub fn raw_function_returns<R: Returns>(
        &mut self,
        name: &str,
        f: impl Fn(&mut dyn Context, &[Value]) -> RunResult<Value> + Send + Sync + 'static,
    ) -> &mut Self {
        self.add(
            name,
            None,
            Vec::new(),
            Box::new(f),
            Some(ReturnHint::Shape(R::RET)),
        )
    }

    /// Like [`raw_function_returns`](Self::raw_function_returns) for
    /// xur-internal types that have no Facet equivalent.
    pub fn raw_function_returns_xur(
        &mut self,
        name: &str,
        ret: XurType,
        f: impl Fn(&mut dyn Context, &[Value]) -> RunResult<Value> + Send + Sync + 'static,
    ) -> &mut Self {
        self.add(
            name,
            None,
            Vec::new(),
            Box::new(f),
            Some(ReturnHint::Xur(ret)),
        )
    }

    /// Like [`function`](Self::function), naming the parameters (the
    /// receiver first) for hovers and docs.
    pub fn named_function<Marker>(
        &mut self,
        name: &str,
        params: &[&str],
        f: impl IntoNativeFn<Marker>,
    ) -> &mut Self {
        let (signature, call) = f.into_native();
        self.add(name, Some(signature), owned(params), call, None)
    }

    /// Like [`method`](Self::method), naming the parameters after the
    /// receiver for hovers and docs.
    pub fn named_method<Recv: ?Sized + 'static, Marker>(
        &mut self,
        name: &str,
        params: &[&str],
        f: impl IntoBuiltinMethod<Recv, Marker>,
    ) -> &mut Self {
        let (signature, call) = f.into_native();
        self.add(name, Some(signature), owned(params), call, None)
    }

    /// Like [`method_mut`](Self::method_mut), naming the parameters after
    /// the receiver for hovers and docs.
    pub fn named_method_mut<Recv: 'static, Marker>(
        &mut self,
        name: &str,
        params: &[&str],
        f: impl IntoBuiltinMethodMut<Recv, Marker>,
    ) -> &mut Self {
        let (signature, call) = f.into_native();
        self.add(name, Some(signature), owned(params), call, None)
    }

    /// The registry being filled in.
    pub fn registry(&self) -> &'r Registry {
        self.registry
    }

    pub(super) fn add_raw(
        &mut self,
        name: &str,
        names: Vec<String>,
        call: Box<CallFn>,
    ) -> NativeFnId {
        let decl = self.registry.add_fn(name, None, names, call);
        let key = (self.ty, Symbol::intern(name));
        self.registry
            .with_inner(|inner| inner.builtin_methods.insert(key, decl.id));
        decl.id
    }

    fn add(
        &mut self,
        name: &str,
        signature: Option<Signature>,
        param_names: Vec<String>,
        call: Box<CallFn>,
        return_hint: Option<ReturnHint>,
    ) -> &mut Self {
        let decl = self.registry.add_fn(name, signature, param_names, call);
        if let Some(hint) = return_hint {
            self.registry.set_return_hint(decl.id, hint);
        }
        let key = (self.ty, Symbol::intern(name));
        self.registry
            .with_inner(|inner| inner.builtin_methods.insert(key, decl.id));
        self
    }
}

fn owned(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| s.to_string()).collect()
}

/// Parameter names for a native type's method, whose signature includes the
/// receiver: `self` and then `params`.
fn with_self(params: &[&str]) -> Vec<String> {
    std::iter::once("self")
        .chain(params.iter().copied())
        .map(String::from)
        .collect()
}
