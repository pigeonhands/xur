use std::collections::HashMap;
use std::marker::PhantomData;

use facet::{Facet, Shape};
use xur_resolve::NativeTypeId;
use xur_span::SpecialIdent;

use super::hooks::TypeHooks;
use super::into_native::{
    IntoBuiltinMethod, IntoBuiltinMethodMut, IntoNativeFn, IntoNativeMethod, IntoNativeMethodMut,
};
use super::{CallFn, Context, NativeFn, NativeType, Owner, Registry, Signature};
use crate::{BuiltinType, RunResult, Value};
use xur_resolve::{NativeVariantDecl, NativeVariantKind};

/// An element type for compound return-type hints.
#[derive(Debug, Clone, Copy)]
pub enum ElemHint {
    /// A Facet shape, introspectable for generics.
    Shape(&'static Shape),
    /// A type name for primitives that have no Facet representation (e.g. `type`).
    Name(&'static str),
    /// The nth type parameter of the receiver (e.g. element type of a list).
    Param(u8),
}

/// A Xur type with no Rust equivalent, for
/// [`RawSig::lsp`](super::RawSig::lsp): what the LSP should infer a raw
/// function returns when its documented return type isn't a shape.
#[derive(Debug, Clone, Copy)]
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
#[derive(Debug, Clone, Copy)]
pub enum ReturnHint {
    Shape(&'static Shape),
    Xur(XurType),
}

/// Adds items to one module of a [`Registry`].
#[derive(Debug)]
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
            inner
                .attribute_modules
                .entry(name.to_owned())
                .or_insert(self.module);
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
        self.add_module_fn(name, Some(signature), Vec::new(), call)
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
        self.add_module_fn(name, Some(signature), names, call)
    }

    /// Registers a function that works on Xur values directly and can use
    /// the running program through its [`Context`]. Hovers and docs show it
    /// as taking anything; [`raw_function_sig`](Self::raw_function_sig) says
    /// what it takes and returns.
    pub fn raw_function(
        &mut self,
        name: &str,
        f: impl Fn(&mut dyn Context, &[Value]) -> RunResult<Value> + Send + Sync + 'static,
    ) -> &mut Self {
        self.add_module_fn(name, None, Vec::new(), Box::new(f))
    }

    /// Registers `function` in this module.
    pub(super) fn add(&mut self, function: NativeFn) -> &mut Self {
        self.registry.register(Owner::Module(self.module), function);
        self
    }

    fn add_module_fn(
        &mut self,
        name: &str,
        signature: Option<Signature>,
        names: Vec<String>,
        call: Box<CallFn>,
    ) -> &mut Self {
        self.add(NativeFn::new(name, signature, names, call))
    }

    /// Registers the Rust type `T` as `name` by its shape alone, without the
    /// `Clone` that [`ty`](Self::ty) asks for and without a [`TypeBuilder`] to
    /// add methods with. Its values are held natively (the live Rust value,
    /// read field by field through the shape) exactly as `ty`'s are; scripts
    /// construct and match them as their own type, not the `record`
    /// primitive.
    ///
    /// A value of a type that isn't `Clone` falls back to a record when it is
    /// reached *nested* in another value (an element of a `Vec<T>`, a field):
    /// there only a borrowed [`Peek`](facet::Peek) is at hand, and owning the
    /// value natively means copying it out with the shape's clone function,
    /// which such a type lacks. So its fields are read into a record instead.
    /// (An owned value, as a function returns, is moved in and never needs
    /// this.)
    ///
    /// `T` must be `Send`, as a native object can be reached from any thread
    /// of the program:
    ///
    /// ```compile_fail
    /// use facet::Facet;
    /// use xur_runtime::Registry;
    ///
    /// #[derive(Facet)]
    /// struct Shared {
    ///     count: std::rc::Rc<u32>,
    /// }
    ///
    /// Registry::new().module("demo").reflect_type::<Shared>("Shared");
    /// ```
    ///
    /// Returns `&mut Self` so calls can be chained. Use [`ty`](Self::ty) when
    /// the type is `Clone` (and to add methods).
    pub fn reflect_type<T: Facet<'static> + Send + 'static>(&mut self, name: &str) -> &mut Self {
        self.push_native_type(name, T::SHAPE, TypeHooks::owned());
        self
    }

    /// [`reflect_type`](Self::reflect_type) for a type known only by its
    /// shape, as a walk over a library's types reaches them (a field of a
    /// field of a root is never named as a `T`).
    ///
    /// # Safety
    ///
    /// Values of the type `shape` describes must be `Send`. A native object
    /// holding one can be moved to, and dropped on, any thread of the
    /// program, and nothing here can check that from a shape.
    pub unsafe fn reflect_shape(&mut self, name: &str, shape: &'static Shape) -> &mut Self {
        self.push_native_type(name, shape, TypeHooks::owned());
        self
    }

    /// Registers a native-backed type and returns its id — the single place a
    /// `NativeType` with hooks is pushed. [`reflect_type`](Self::reflect_type),
    /// [`reflect_shape`](Self::reflect_shape),
    /// [`ty_named`](Self::ty_named) and [`ty_borrowing`](Self::ty_borrowing) all
    /// go through here; they differ only in the hooks and what they return.
    fn push_native_type(
        &mut self,
        name: &str,
        shape: &'static Shape,
        hooks: TypeHooks,
    ) -> NativeTypeId {
        let module = self.module;
        self.registry.with_inner(|inner| {
            let ty = NativeType {
                name: name.to_owned(),
                shape,
                functions: Vec::new(),
                by_name: HashMap::new(),
                hooks: Some(hooks),
                explicit_variants: None,
            };
            let id = inner.add_type(module, ty);
            inner
                .by_shape
                .entry(shape)
                .or_default()
                .native
                .get_or_insert(id);
            id
        })
    }

    /// Registers a `#[repr(inttype)]` enum whose variants are integer
    /// constants. Each `(name, value)` pair becomes a unit variant that
    /// lowers to `Const(Int(value))`.
    pub fn repr_enum(&mut self, name: &str, variants: &[(&str, i64)]) -> &mut Self {
        self.repr_enum_type(name, variants);
        self
    }

    /// [`repr_enum`](Self::repr_enum), giving the type's id, for signatures
    /// that take or return it ([`TypeDesc::Native`](crate::TypeDesc::Native)).
    pub fn repr_enum_type(&mut self, name: &str, variants: &[(&str, i64)]) -> NativeTypeId {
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
            let ty = NativeType {
                name: name.to_owned(),
                shape: <()>::SHAPE,
                functions: Vec::new(),
                by_name: HashMap::new(),
                hooks: None,
                explicit_variants: Some(variant_decls),
            };
            inner.add_type(module, ty)
        })
    }

    /// A [`TypeBuilder`] for the type `T`, already registered by this or
    /// another module's [`ty`](Self::ty) or
    /// [`reflect_type`](Self::reflect_type), or by a walk over a library's
    /// types. Use it to add `.method`s to a type registered elsewhere.
    ///
    /// # Panics
    ///
    /// If `T` has not been registered;
    /// [`try_ty_existing`](Self::try_ty_existing) returns `None` instead.
    pub fn ty_existing<T: Facet<'static> + Clone + Send + 'static>(
        &mut self,
    ) -> TypeBuilder<'_, T> {
        self.try_ty_existing().unwrap_or_else(|| {
            panic!(
                "`{}` must be registered before methods are added to it",
                T::SHAPE
            )
        })
    }

    /// [`ty_existing`](Self::ty_existing), or `None` if `T` has not been
    /// registered: for a module that adds methods to a type another module
    /// may or may not provide.
    pub fn try_ty_existing<T: Facet<'static> + Clone + Send + 'static>(
        &mut self,
    ) -> Option<TypeBuilder<'_, T>> {
        let id = self.registry.type_of_shape(T::SHAPE)?;
        Some(TypeBuilder {
            registry: self.registry,
            ty: id,
            _ty: PhantomData,
        })
    }

    /// Registers the Rust type `T` as a native object under its own type name
    /// — the common case of [`ty_named`](Self::ty_named) where the Xur name
    /// matches the Rust type. Use `ty_named` to register under a different name.
    pub fn ty<T: Facet<'static> + Clone + Send + 'static>(&mut self) -> TypeBuilder<'_, T> {
        self.ty_named(T::SHAPE.type_identifier)
    }

    /// Registers the Rust type `T` as `name`. Values of `T` passed to Xur
    /// become native objects holding the Rust value, with methods. This is
    /// [`reflect_type`](Self::reflect_type)'s registration (same native-backed
    /// representation) plus a [`TypeBuilder`] for `T`-typed methods — so use it
    /// when you have the Rust type and it is `Clone + Send`. See [`ty`](Self::ty)
    /// for the auto-named shorthand.
    pub fn ty_named<T: Facet<'static> + Clone + Send + 'static>(
        &mut self,
        name: &str,
    ) -> TypeBuilder<'_, T> {
        let id = self.push_native_type(name, T::SHAPE, TypeHooks::owned());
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
        let id = self.push_native_type(name, T::SHAPE, TypeHooks::borrowing());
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

impl<T> std::fmt::Debug for TypeBuilder<'_, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TypeBuilder")
            .field("ty", &self.ty)
            .finish_non_exhaustive()
    }
}

impl<T: Facet<'static> + 'static> TypeBuilder<'_, T> {
    /// Registers the associated function `Type::name`. If its first
    /// parameter is `T` it can also be called as a method, on a copy.
    pub fn function<Marker>(&mut self, name: &str, f: impl IntoNativeFn<Marker>) -> &mut Self {
        let (signature, call) = f.into_native();
        self.add(name, Some(signature), Vec::new(), call)
    }

    /// Registers a function working on Xur values directly, with the
    /// object first when called as a method. For methods taking or
    /// returning arbitrary Xur values, like a channel's `send`.
    pub fn raw_function(
        &mut self,
        name: &str,
        f: impl Fn(&mut dyn Context, &[Value]) -> RunResult<Value> + Send + Sync + 'static,
    ) -> &mut Self {
        self.add(name, None, Vec::new(), Box::new(f))
    }

    /// Registers a method taking `&self`: `value.name(args)` in Xur.
    pub fn method<Marker>(&mut self, name: &str, f: impl IntoNativeMethod<T, Marker>) -> &mut Self {
        let (signature, call) = f.into_native();
        self.add(name, Some(signature), Vec::new(), call)
    }

    /// Registers a method taking `&mut self`, which changes the object in
    /// place.
    pub fn method_mut<Marker>(
        &mut self,
        name: &str,
        f: impl IntoNativeMethodMut<T, Marker>,
    ) -> &mut Self {
        let (signature, call) = f.into_native();
        self.add(name, Some(signature), Vec::new(), call)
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
        self.add(name, Some(signature), owned(params), call)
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
        self.add(name, Some(signature), with_self(params), call)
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
        self.add(name, Some(signature), with_self(params), call)
    }

    /// The registry being filled in.
    pub fn registry(&self) -> &Registry {
        self.registry
    }

    /// Registers `function` for this type.
    pub(super) fn add_fn(&mut self, function: NativeFn) -> &mut Self {
        self.registry.register(Owner::Type(self.ty), function);
        self
    }

    fn add(
        &mut self,
        name: &str,
        signature: Option<Signature>,
        param_names: Vec<String>,
        call: Box<CallFn>,
    ) -> &mut Self {
        self.add_fn(NativeFn::new(name, signature, param_names, call))
    }
}

/// Adds methods to a built-in type, like `list` or `str`.
#[derive(Debug)]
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
        let (mut signature, call) = f.into_native();
        signature.receiver_first = true;
        self.add(name, Some(signature), Vec::new(), call)
    }

    /// Registers a method that borrows the receiver without cloning:
    /// `|bytes: &[u8], i: i64| -> Option<i64>`.
    ///
    /// `Recv` is `[u8]` for bytes or `str` for strings — any type that
    /// implements [`BuiltinRecv`](super::BuiltinRecv).
    pub fn method<Recv: ?Sized + 'static, Marker>(
        &mut self,
        name: &str,
        f: impl IntoBuiltinMethod<Recv, Marker>,
    ) -> &mut Self {
        let (signature, call) = f.into_native();
        self.add(name, Some(signature), Vec::new(), call)
    }

    /// Like [`method`](Self::method) but borrows mutably:
    /// `|bytes: &mut Vec<u8>, val: i64| { bytes.push(val as u8); }`.
    pub fn method_mut<Recv: 'static, Marker>(
        &mut self,
        name: &str,
        f: impl IntoBuiltinMethodMut<Recv, Marker>,
    ) -> &mut Self {
        let (signature, call) = f.into_native();
        self.add(name, Some(signature), Vec::new(), call)
    }

    /// Registers a method working on Xur values directly, with the receiver
    /// first; needed to change a list in place.
    pub fn raw_function(
        &mut self,
        name: &str,
        f: impl Fn(&mut dyn Context, &[Value]) -> RunResult<Value> + Send + Sync + 'static,
    ) -> &mut Self {
        self.add(name, None, Vec::new(), Box::new(f))
    }

    /// Like [`function`](Self::function), naming the parameters (the
    /// receiver first) for hovers and docs.
    pub fn named_function<Marker>(
        &mut self,
        name: &str,
        params: &[&str],
        f: impl IntoNativeFn<Marker>,
    ) -> &mut Self {
        let (mut signature, call) = f.into_native();
        signature.receiver_first = true;
        self.add(name, Some(signature), owned(params), call)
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
        self.add(name, Some(signature), owned(params), call)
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
        self.add(name, Some(signature), owned(params), call)
    }

    /// The registry being filled in.
    pub fn registry(&self) -> &'r Registry {
        self.registry
    }

    /// Registers `function` as a method of this built-in type.
    pub(super) fn add_fn(&mut self, function: NativeFn) -> &mut Self {
        self.registry.register(Owner::Builtin(self.ty), function);
        self
    }

    fn add(
        &mut self,
        name: &str,
        signature: Option<Signature>,
        param_names: Vec<String>,
        call: Box<CallFn>,
    ) -> &mut Self {
        self.add_fn(NativeFn::new(name, signature, param_names, call))
    }
}

fn owned(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| s.to_string()).collect()
}

/// Parameter names for a native type's method, whose signature includes the
/// receiver: `self` and then `params`.
fn with_self(params: &[&str]) -> Vec<String> {
    std::iter::once(SpecialIdent::SelfValue.as_ref())
        .chain(params.iter().copied())
        .map(String::from)
        .collect()
}
