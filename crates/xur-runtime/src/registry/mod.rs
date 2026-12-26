//! Registering Rust functions and types as Xur modules.
//!
//! ```
//! use facet::Facet;
//! use xur_runtime::Registry;
//!
//! #[derive(Facet, Clone)]
//! struct Point {
//!     x: f64,
//!     y: f64,
//! }
//!
//! let registry = Registry::new();
//! registry
//!     .module("std::math")
//!     .function("sqrt", |x: f64| x.sqrt())
//!     .function("max", |a: i64, b: i64| a.max(b));
//! registry
//!     .module("geo")
//!     .ty::<Point>()
//!     // `Point::new(1.0, 2.0)`
//!     .function("new", |x: f64, y: f64| Point { x, y })
//!     // `p.norm()`
//!     .method("norm", |p: &Point| p.x.hypot(p.y))
//!     // `p.scale(2.0)`
//!     .method_mut("scale", |p: &mut Point, k: f64| {
//!         p.x *= k;
//!         p.y *= k;
//!     });
//! assert!(registry.type_id_in("geo", "Point").is_some());
//! ```
//!
//! Any `Fn(A, B, ...) -> R` whose argument and return types implement
//! [`Facet`] can be registered: arguments are converted from Xur values and
//! the result back with [`convert`](crate::convert). Functions that need the
//! running program itself, such as `std::import`, are registered with
//! [`ModuleBuilder::raw_function`] (or
//! [`raw_function_sig`](ModuleBuilder::raw_function_sig), which also says
//! what they take and return) and receive a [`Context`].
//!
//! Values of a registered type live in Xur as [`Value::Native`]: the Rust
//! value itself, shared, so methods taking `&mut self` change it in place.
//! Its fields can be read (`p.x`) and it is displayed with its `Display` or
//! `Debug` implementation.

mod attribute;
mod builder;
mod context;
mod hooks;
mod into_native;
mod names;
mod provider;
mod raw_sig;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use facet::{Facet, Peek, Shape, StructKind, StructType, Type, UserType};
use xur_resolve::{
    DefId, NativeFnDecl, NativeFnId, NativeModule, NativeTypeDecl, NativeTypeId, NativeVariantDecl,
    NativeVariantKind, macros::MacroExpander,
};

use xur_span::Symbol;

use crate::convert::{Builder, ConvertCx, reflect_error};
use crate::value::NativeObject;
use crate::{BuiltinType, RunResult, RuntimeError, TypeDesc, Value};

pub use builder::{BuiltinBuilder, ElemHint, ModuleBuilder, ReturnHint, TypeBuilder, XurType};
pub use context::Context;
pub use into_native::{
    BuiltinRecv, BuiltinRecvMut, IntoBuiltinMethod, IntoBuiltinMethodMut, IntoNativeFn,
    IntoNativeMethod, IntoNativeMethodMut,
};
pub use raw_sig::{RawParam, RawSig};

use crate::erased::ErasedValue;
use hooks::{TypeHooks, display_from_peek, field_from_peek};

/// Named unions with up to this many options print inline (`str | bytes`).
pub const ALIAS_INLINE_MAX: usize = 3;

pub(crate) type CallFn = dyn Fn(&mut dyn Context, &[Value]) -> RunResult<Value> + Send + Sync;

/// The Rust types of a typed native function, for checking calls.
#[derive(Debug, Clone)]
pub struct Signature {
    pub params: Vec<&'static Shape>,
    pub ret: &'static Shape,
    pub param_names: Vec<String>,
    /// The parameters' types for display, one per entry in `params`.
    pub param_types: Vec<TypeDesc>,
    /// The return type for display.
    pub ret_type: TypeDesc,
    /// How many leading parameters are required; the rest are optional.
    pub required: usize,
    /// Whether `params` starts with the receiver of a builtin method:
    /// true for one registered with `.function`, which takes it as an
    /// ordinary first parameter. (A registered type's methods always list
    /// it, as their type's shape.)
    pub receiver_first: bool,
    /// Whether the last parameter stands for any number of arguments, each
    /// of its type (see [`Rest`](crate::Rest)).
    pub rest: bool,
}

impl Signature {
    /// Whether the parameter at `index` stands for any number of arguments.
    pub fn is_rest(&self, index: usize) -> bool {
        self.rest && index + 1 == self.params.len()
    }
}

/// A function implemented in Rust, as registered.
pub struct NativeFn {
    pub name: String,
    /// `None` for raw functions, which take any arguments.
    pub signature: Option<Signature>,
    /// Return type for raw functions that lack a full signature.
    pub return_hint: Option<ReturnHint>,
    /// What a raw function takes and returns, when it says.
    pub raw_sig: Option<RawSig>,
    pub param_names: Vec<String>,
    call: Box<CallFn>,
}

impl fmt::Debug for NativeFn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeFn")
            .field("name", &self.name)
            .field("signature", &self.signature)
            .field("return_hint", &self.return_hint)
            .field("raw_sig", &self.raw_sig)
            .field("param_names", &self.param_names)
            .finish_non_exhaustive()
    }
}

impl NativeFn {
    /// A function with no return hint or documented signature yet.
    pub(super) fn new(
        name: &str,
        signature: Option<Signature>,
        param_names: Vec<String>,
        call: Box<CallFn>,
    ) -> Self {
        Self {
            name: name.to_owned(),
            signature,
            return_hint: None,
            raw_sig: None,
            param_names,
            call,
        }
    }

    pub fn call(&self, cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
        (self.call)(cx, args)
    }

    /// Whether its last parameter stands for any number of arguments.
    pub fn takes_rest(&self) -> bool {
        match (&self.signature, &self.raw_sig) {
            (Some(signature), _) => signature.rest,
            (None, Some(raw)) => raw.params.last().is_some_and(|param| param.rest),
            (None, None) => false,
        }
    }
}

pub(super) struct NativeType {
    name: String,
    shape: &'static Shape,
    functions: Vec<NativeFnDecl>,
    /// `functions` by name, for method lookup. When two functions share a
    /// name, the first registered wins.
    by_name: HashMap<Symbol, NativeFnId>,
    /// `None` for types registered by shape only, whose values are
    /// records rather than native objects.
    hooks: Option<TypeHooks>,
    /// Explicit variant declarations for repr enums registered from Rust.
    /// When set, these are used instead of deriving variants from the shape.
    explicit_variants: Option<Vec<NativeVariantDecl>>,
}

/// What a native function is registered in.
#[derive(Clone, Copy)]
pub(super) enum Owner {
    /// The module at this index.
    Module(usize),
    /// A native type, as an associated function or method.
    Type(NativeTypeId),
    /// A built-in type, as a method.
    Builtin(BuiltinType),
}

/// Fills in a lazy module, the first time a program uses it.
type ModuleInit = Box<dyn FnOnce(&mut ModuleBuilder<'_>) + Send + Sync>;

struct ModuleData {
    name: String,
    /// For a lazy module not yet needed, what registers its contents.
    init: Option<ModuleInit>,
    children: Vec<usize>,
    functions: Vec<NativeFnDecl>,
    types: Vec<NativeTypeId>,
    macros: HashMap<String, Arc<dyn MacroExpander>>,
    attributes: HashMap<String, attribute::AttributeSpec>,
}

/// Every native function and type, organised into modules.
///
/// A registry is shared by every thread of a running program and by name
/// resolution, which may expand lazy modules while a native function runs,
/// so it is internally locked: each operation holds the lock only briefly,
/// and functions are handed out as `Arc`s to call without it.
#[derive(Default)]
pub struct Registry {
    inner: RwLock<Inner>,
    /// Bumped on every change, so callers that cache lookups (such as the
    /// VM's method cache) can tell their entries may be stale.
    epoch: AtomicU64,
    /// Whether programs may follow a pointer into this process.
    memory_access: AtomicBool,
}

#[derive(Default)]
struct Inner {
    fns: Vec<Arc<NativeFn>>,
    /// Methods of built-in values, such as `list.push`.
    builtin_methods: HashMap<(BuiltinType, Symbol), NativeFnId>,
    types: Vec<NativeType>,
    modules: Vec<ModuleData>,
    /// Modules that are not submodules of another, like `std`.
    roots: Vec<usize>,
    /// What is registered for each shape: its native type and its
    /// conversion. Conversions are for shapes facet cannot see inside.
    by_shape: HashMap<&'static Shape, ShapeEntry>,
    /// Each type name's first registration, for lookups by bare name.
    types_by_name: HashMap<String, NativeTypeId>,
    /// The module of each attribute name's first registration, for lookups
    /// by bare name.
    attribute_modules: HashMap<String, usize>,
    /// The functions every enum defined in Xur has (`from_str`, `len`,
    /// `values`), by the enum's definition, so asking again for an enum
    /// already seen registers nothing.
    enum_builtins: HashMap<DefId, Vec<NativeFnDecl>>,
}

/// What the registry knows about one shape. Both are the first registered,
/// so a later registration for the same shape doesn't replace them.
#[derive(Clone, Copy, Default)]
pub(crate) struct ShapeEntry {
    /// The native type registered with hooks for the shape.
    pub(crate) native: Option<NativeTypeId>,
    /// The conversion to Xur registered for the shape.
    pub(crate) converter: Option<Converter>,
}

/// The fields a record of a type registered by shape is built with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordCtor {
    pub kind: NativeVariantKind,
    /// In declaration order; `0`, `1`, ... for tuple fields.
    pub fields: Vec<Symbol>,
}

/// The variants of an enum's shape, as resolution declares them.
fn variant_decls(shape: &'static Shape) -> Vec<NativeVariantDecl> {
    let Type::User(UserType::Enum(en)) = shape.ty else {
        return Vec::new();
    };
    en.variants
        .iter()
        .map(|variant| NativeVariantDecl {
            name: variant.name.to_owned(),
            kind: variant_kind(variant.data.kind),
            repr_value: None,
        })
        .collect()
}

fn variant_kind(kind: StructKind) -> NativeVariantKind {
    match kind {
        StructKind::Unit => NativeVariantKind::Unit,
        StructKind::Tuple | StructKind::TupleStruct => NativeVariantKind::Tuple,
        StructKind::Struct => NativeVariantKind::Named,
    }
}

/// Converts a value of some shape to Xur, given a peek at it.
pub type Converter = fn(&dyn ConvertCx, Peek<'_, 'static>) -> RunResult<Value>;

/// A summary: how much is registered, not the contents.
impl fmt::Debug for Registry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let inner = self.read();
        f.debug_struct("Registry")
            .field("functions", &inner.fns.len())
            .field("types", &inner.types.len())
            .field("modules", &inner.modules.len())
            .field("epoch", &self.epoch())
            .finish()
    }
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    fn read(&self) -> RwLockReadGuard<'_, Inner> {
        self.inner.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Locks the registry for a change. The epoch advances once the lock is
    /// held: a reader that sees the new epoch can only look things up after
    /// the change is made, and a lookup cached under the old epoch was read
    /// before it.
    fn write(&self) -> RwLockWriteGuard<'_, Inner> {
        let inner = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        self.epoch.fetch_add(1, Ordering::Release);
        inner
    }

    /// A counter that changes whenever the registry does. A lookup cached at
    /// one epoch is still valid while the epoch is unchanged.
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// Lets programs read and write this process's memory through their
    /// pointers: `*p`, `p.field` and `p.field = value`. Without it a program
    /// can hold a pointer and not follow it.
    pub fn allow_memory_access(&self) {
        self.memory_access.store(true, Ordering::Relaxed);
    }

    /// Whether programs may follow a pointer into this process.
    pub fn allows_memory_access(&self) -> bool {
        self.memory_access.load(Ordering::Relaxed)
    }

    /// The module at `path`, such as `std::io`, created if needed.
    pub fn module(&self, path: &str) -> ModuleBuilder<'_> {
        let module = self.write().module_at(path);
        ModuleBuilder::new(self, module)
    }

    /// Registers the module at `path` lazily: `init` registers its contents
    /// the first time a program looks inside it, so large modules that a
    /// program doesn't use cost nothing.
    pub fn lazy_module(
        &self,
        path: &str,
        init: impl FnOnce(&mut ModuleBuilder<'_>) + Send + Sync + 'static,
    ) {
        let mut inner = self.write();
        let module = inner.module_at(path);
        inner.modules[module].init = Some(Box::new(init));
    }

    /// Methods of the built-in type `ty`, such as `list.push(x)`.
    pub fn builtin(&self, ty: BuiltinType) -> BuiltinBuilder<'_> {
        BuiltinBuilder::new(self, ty)
    }

    /// The method `name` of the built-in type `ty`.
    pub fn builtin_method(&self, ty: BuiltinType, name: &str) -> Option<NativeFnId> {
        self.builtin_method_sym(ty, Symbol::intern(name))
    }

    /// [`builtin_method`](Self::builtin_method) by interned name.
    pub fn builtin_method_sym(&self, ty: BuiltinType, name: Symbol) -> Option<NativeFnId> {
        self.read().builtin_methods.get(&(ty, name)).copied()
    }

    /// The function `name` registered for the native type `ty`.
    pub fn type_function(&self, ty: NativeTypeId, name: &str) -> Option<NativeFnId> {
        self.type_function_sym(ty, Symbol::intern(name))
    }

    /// [`type_function`](Self::type_function) by interned name.
    pub fn type_function_sym(&self, ty: NativeTypeId, name: Symbol) -> Option<NativeFnId> {
        self.read().types[ty.0 as usize].by_name.get(&name).copied()
    }

    /// The functions of the native type `ty` that can be called as methods:
    /// those whose first parameter is the type itself, and raw functions.
    pub fn type_methods(&self, ty: NativeTypeId) -> Vec<String> {
        let inner = self.read();
        let native = &inner.types[ty.0 as usize];
        native
            .functions
            .iter()
            .filter(|decl| match &inner.fns[decl.id.0 as usize].signature {
                Some(signature) => signature.params.first() == Some(&native.shape),
                None => true,
            })
            .map(|decl| decl.name.clone())
            .collect()
    }

    /// The names of the methods of the built-in type `ty`, sorted.
    pub fn builtin_methods(&self, ty: BuiltinType) -> Vec<String> {
        let mut names: Vec<_> = self
            .read()
            .builtin_methods
            .keys()
            .filter(|(builtin, _)| *builtin == ty)
            .map(|(_, name)| name.as_str().to_owned())
            .collect();
        names.sort();
        names
    }

    /// The names of the fields of the native type `ty`, if it is a struct.
    pub fn type_fields(&self, ty: NativeTypeId) -> Vec<String> {
        let shape = self.read().types[ty.0 as usize].shape;
        match shape.ty {
            Type::User(UserType::Struct(StructType { fields, .. })) => {
                fields.iter().map(|field| field.name.to_owned()).collect()
            }
            _ => Vec::new(),
        }
    }

    /// How many native functions are registered (ids are `0..count`).
    pub fn function_count(&self) -> usize {
        self.read().fns.len()
    }

    pub fn function(&self, id: NativeFnId) -> Arc<NativeFn> {
        Arc::clone(&self.read().fns[id.0 as usize])
    }

    pub fn type_name(&self, id: NativeTypeId) -> String {
        self.read().types[id.0 as usize].name.clone()
    }

    /// The Rust shape `id` was registered with: its fields, variants and
    /// the doc comments on all of them (`shape.doc`, `field.doc`), for
    /// generated docs.
    pub fn type_shape(&self, id: NativeTypeId) -> &'static Shape {
        self.read().types[id.0 as usize].shape
    }

    /// The `///` documentation on the reflected type `id` was registered with
    /// (facet `Shape.doc`), joined into prose — for LSP hover and generated docs.
    pub fn type_doc(&self, id: NativeTypeId) -> Option<String> {
        crate::doc::doc_text(self.type_shape(id).doc)
    }

    /// The `///` documentation on a reflected enum's `variant` (facet
    /// `Variant.doc`), joined into prose; `None` if `id` isn't an enum, has no
    /// such variant, or the variant is undocumented.
    pub fn variant_doc(&self, id: NativeTypeId, variant: &str) -> Option<String> {
        let Type::User(UserType::Enum(en)) = self.type_shape(id).ty else {
            return None;
        };
        let v = en.variants.iter().find(|v| v.name == variant)?;
        crate::doc::doc_text(v.doc)
    }

    /// The native type registered under `name`. When modules register
    /// different types under one name, this is the first registered; use
    /// [`type_id_in`](Self::type_id_in) to pick one by its module.
    pub fn type_id_by_name(&self, name: &str) -> Option<NativeTypeId> {
        self.read().types_by_name.get(name).copied()
    }

    /// The native type registered as `name` in the module at `module_path`
    /// (such as `std::io`), whose contents are registered first if the
    /// module is lazy.
    pub fn type_id_in(&self, module_path: &str, name: &str) -> Option<NativeTypeId> {
        let path: Vec<&str> = module_path.split("::").collect();
        let module = self.expanded_module(&path)?;
        let inner = self.read();
        inner.modules[module]
            .types
            .iter()
            .copied()
            .find(|id| inner.types[id.0 as usize].name == name)
    }

    /// The native type registered for `shape`, if any.
    pub fn type_of_shape(&self, shape: &'static Shape) -> Option<NativeTypeId> {
        self.shape_entry(shape).native
    }

    /// Everything registered for `shape`, in one lookup.
    pub(crate) fn shape_entry(&self, shape: &'static Shape) -> ShapeEntry {
        self.read().by_shape.get(shape).copied().unwrap_or_default()
    }

    /// Whether values of the native type `ty` borrow kept-alive memory, so
    /// they cannot be cloned out or rebuilt (and have no record fallback).
    pub(crate) fn is_borrowing(&self, ty: NativeTypeId) -> bool {
        self.read().types[ty.0 as usize]
            .hooks
            .is_some_and(|hooks| hooks.borrowing)
    }

    /// Converts values of `shape` to Xur with `convert`, for types facet
    /// cannot see inside, such as opaque ones. Such values cannot be
    /// converted back.
    pub fn converter(&self, shape: &'static Shape, convert: Converter) {
        self.write()
            .by_shape
            .entry(shape)
            .or_default()
            .converter
            .get_or_insert(convert);
    }

    /// Whether a conversion is registered for `shape`.
    pub fn has_converter(&self, shape: &'static Shape) -> bool {
        self.converter_of(shape).is_some()
    }

    /// The conversion registered for `shape`, if any.
    pub(crate) fn converter_of(&self, shape: &'static Shape) -> Option<Converter> {
        self.shape_entry(shape).converter
    }

    /// How a value of the type `ty`, registered by shape, is built: the
    /// fields of the struct itself, or of its enum variant `variant`.
    /// `None` if there is no such struct or variant.
    pub fn record_ctor(&self, ty: NativeTypeId, variant: Option<Symbol>) -> Option<RecordCtor> {
        let shape = self.read().types[ty.0 as usize].shape;
        let data = match (shape.ty, variant) {
            (Type::User(UserType::Struct(st)), None) => st,
            (Type::User(UserType::Enum(en)), Some(variant)) => {
                en.variants
                    .iter()
                    .find(|v| v.name == variant.as_str())?
                    .data
            }
            _ => return None,
        };
        Some(RecordCtor {
            kind: variant_kind(data.kind),
            fields: data
                .fields
                .iter()
                .map(|field| Symbol::intern(field.name))
                .collect(),
        })
    }

    /// Whether any type, of either kind, is registered for `shape`.
    pub fn has_shape(&self, shape: &'static Shape) -> bool {
        self.read().types.iter().any(|ty| ty.shape == shape)
    }

    /// Reads field `name` of a native object. `None` if it has no such field;
    /// an error if the field can't be converted, or the object is in use by a
    /// method still running on this thread.
    pub fn field(
        &self,
        cx: &dyn ConvertCx,
        object: &NativeObject,
        name: &str,
    ) -> Option<RunResult<Value>> {
        match object.try_with_peek(|peek| field_from_peek(cx, peek, name)) {
            Ok(field) => field,
            Err(_) => Some(Err(self.in_use(object.ty))),
        }
    }

    /// A native object's `Display`, or else its `Debug`. When the Rust type
    /// has neither, or the object is in use by a method still running on this
    /// thread, its Xur type name in angle brackets (`<AnyImage>`).
    pub fn display(&self, object: &NativeObject) -> String {
        object
            .try_with_peek(display_from_peek)
            .ok()
            .flatten()
            .unwrap_or_else(|| format!("<{}>", self.type_name(object.ty)))
    }

    /// Whether two native objects are equal by their Rust `PartialEq`. An
    /// object in use by a method still running on this thread equals only
    /// itself.
    pub fn native_eq(&self, a: &NativeObject, b: &NativeObject) -> bool {
        if a.ty != b.ty {
            return false;
        }
        if std::ptr::eq(a, b) {
            return true;
        }
        NativeObject::try_with_peek_pair(a, b, |a, b| a == b).unwrap_or(false)
    }

    /// The error for reaching an object of type `ty` from inside a call that
    /// holds it.
    pub(crate) fn in_use(&self, ty: NativeTypeId) -> RuntimeError {
        RuntimeError::new(format!(
            "`{}` is in use: one of its methods is still running",
            self.type_name(ty)
        ))
    }

    /// A native object of the type registered for `T`, holding `value` and
    /// keeping `keep_alive` alive with it so any memory `value` borrows
    /// stays valid. For types like `PEFile<'static>` that borrow a file's
    /// bytes: the bytes go in `keep_alive`.
    pub fn borrowing_object<T: Facet<'static> + Send + 'static>(
        &self,
        value: T,
        keep_alive: Arc<dyn std::any::Any + Send + Sync>,
    ) -> RunResult<Value> {
        let ty = self
            .type_of_shape(T::SHAPE)
            .ok_or_else(|| RuntimeError::new(format!("`{}` is not a registered type", T::SHAPE)))?;
        let object = NativeObject::borrowing(ty, value, keep_alive);
        Ok(Value::native(object))
    }

    /// A native object holding a clone of the registered value behind `peek`,
    /// cloned via its shape's vtable. `None` when the type borrows kept-alive
    /// memory (so a clone would dangle) or has no `Clone`.
    pub(crate) fn object_from_peek(
        &self,
        ty: NativeTypeId,
        peek: Peek<'_, 'static>,
    ) -> Option<NativeObject> {
        if self.hooks(ty).borrowing {
            return None;
        }
        let value = ErasedValue::clone_from_peek(peek)?;
        Some(NativeObject::erased(ty, value))
    }

    /// Writes a clone of `object` into a builder for its type: clone the value
    /// through its shape's vtable, then move that clone's bytes into the
    /// builder (and free the now-emptied clone without dropping it).
    pub(crate) fn set_object(&self, partial: Builder, object: &NativeObject) -> RunResult<Builder> {
        if self.hooks(object.ty).borrowing {
            return Err(RuntimeError::new(format!(
                "`{}` cannot be moved into a value",
                self.type_name(object.ty)
            )));
        }
        let clone = object
            .try_with_peek(ErasedValue::clone_from_peek)
            .map_err(|_| self.in_use(object.ty))?
            .ok_or_else(|| {
                RuntimeError::new(format!(
                    "`{}` cannot be moved into a value",
                    self.type_name(object.ty)
                ))
            })?;
        // SAFETY: `clone` owns a valid value of the shape the builder's current
        // frame expects (same type); `set_from_peek` moves those bytes in. The
        // clone's storage is then freed without dropping the moved-out value.
        let result = unsafe { partial.set_from_peek(&clone.peek()) };
        match result {
            Ok(partial) => {
                clone.forget_value();
                Ok(partial)
            }
            // On error the builder is untouched and `clone` drops normally.
            Err(err) => Err(reflect_error(err)),
        }
    }

    /// The per-type hooks of a native-backed type. Every native object exists
    /// for such a type.
    fn hooks(&self, ty: NativeTypeId) -> TypeHooks {
        self.read().types[ty.0 as usize]
            .hooks
            .expect("native objects only exist for types registered with their Rust type")
    }

    /// The registered modules as name resolution sees them.
    pub fn decls(&self) -> Vec<NativeModule> {
        let inner = self.read();
        inner
            .roots
            .iter()
            .map(|&module| inner.decl(module))
            .collect()
    }

    /// Registers the contents of the lazy module at `path`, if not yet
    /// registered, and describes it.
    ///
    /// # Panics
    ///
    /// If there is no module at `path`; [`try_expand`](Self::try_expand)
    /// returns `None` instead.
    pub fn expand(&self, path: &[String]) -> NativeModule {
        self.try_expand(path)
            .unwrap_or_else(|| panic!("no native module `{}`", path.join("::")))
    }

    /// [`expand`](Self::expand), or `None` if there is no module at `path`.
    pub fn try_expand(&self, path: &[String]) -> Option<NativeModule> {
        let (module, init) = {
            let mut inner = self.write();
            let module = inner.find(path)?;
            (module, inner.modules[module].init.take())
        };
        // The initializer registers through the builder, which locks.
        if let Some(init) = init {
            init(&mut ModuleBuilder::new(self, module));
        }
        Some(self.read().decl(module))
    }

    /// Adds a function that belongs to no module or type, and describes it.
    pub fn add_fn(
        &self,
        name: &str,
        signature: Option<Signature>,
        param_names: Vec<String>,
        call: Box<CallFn>,
    ) -> NativeFnDecl {
        self.write()
            .add_fn(NativeFn::new(name, signature, param_names, call))
    }

    /// Adds `function`, complete, to `owner`. One step under one lock, so no
    /// other thread sees the function without its owner, or half described.
    pub(super) fn register(&self, owner: Owner, function: NativeFn) -> NativeFnId {
        let mut inner = self.write();
        let decl = inner.add_fn(function);
        let id = decl.id;
        match owner {
            Owner::Module(module) => inner.modules[module].functions.push(decl),
            Owner::Type(ty) => inner.add_type_fn(ty, decl),
            Owner::Builtin(ty) => {
                let key = (ty, Symbol::intern(&decl.name));
                inner.builtin_methods.insert(key, id);
            }
        }
        id
    }

    fn with_inner<R>(&self, f: impl FnOnce(&mut Inner) -> R) -> R {
        f(&mut self.write())
    }
}

impl Inner {
    /// Adds `decl` to the functions of the native type `ty`.
    fn add_type_fn(&mut self, ty: NativeTypeId, decl: NativeFnDecl) {
        let native = &mut self.types[ty.0 as usize];
        native
            .by_name
            .entry(Symbol::intern(&decl.name))
            .or_insert(decl.id);
        native.functions.push(decl);
    }

    /// Adds `ty` to `module`.
    fn add_type(&mut self, module: usize, ty: NativeType) -> NativeTypeId {
        let id = NativeTypeId(self.types.len() as u32);
        self.types_by_name.entry(ty.name.clone()).or_insert(id);
        self.types.push(ty);
        self.modules[module].types.push(id);
        id
    }

    fn module_at(&mut self, path: &str) -> usize {
        let mut names = path.split("::");
        let root = names.next().expect("split yields at least one item");
        let mut module = self.child(None, root);
        for name in names {
            module = self.child(Some(module), name);
        }
        module
    }

    fn find(&self, path: &[String]) -> Option<usize> {
        let mut module: Option<usize> = None;
        for name in path {
            let siblings = match module {
                Some(parent) => &self.modules[parent].children,
                None => &self.roots,
            };
            module = Some(*siblings.iter().find(|&&m| self.modules[m].name == *name)?);
        }
        module
    }

    fn decl(&self, module: usize) -> NativeModule {
        let data = &self.modules[module];
        if data.init.is_some() {
            return NativeModule {
                name: data.name.clone(),
                lazy: true,
                ..NativeModule::default()
            };
        }
        NativeModule {
            name: data.name.clone(),
            lazy: false,
            functions: data.functions.clone(),
            types: data
                .types
                .iter()
                .map(|&id| {
                    let ty = &self.types[id.0 as usize];
                    NativeTypeDecl {
                        name: ty.name.clone(),
                        id,
                        functions: ty.functions.clone(),
                        variants: if let Some(ref v) = ty.explicit_variants {
                            v.clone()
                        } else {
                            variant_decls(ty.shape)
                        },
                    }
                })
                .collect(),
            modules: data
                .children
                .iter()
                .map(|&child| self.decl(child))
                .collect(),
        }
    }

    /// The submodule `name` of `parent` (or the root module `name`).
    fn child(&mut self, parent: Option<usize>, name: &str) -> usize {
        let siblings = match parent {
            Some(parent) => &self.modules[parent].children,
            None => &self.roots,
        };
        if let Some(&existing) = siblings.iter().find(|&&m| self.modules[m].name == name) {
            return existing;
        }
        let module = self.modules.len();
        self.modules.push(ModuleData {
            name: name.to_owned(),
            init: None,
            children: Vec::new(),
            functions: Vec::new(),
            types: Vec::new(),
            macros: HashMap::new(),
            attributes: HashMap::new(),
        });
        match parent {
            Some(parent) => self.modules[parent].children.push(module),
            None => self.roots.push(module),
        }
        module
    }

    fn add_fn(&mut self, function: NativeFn) -> NativeFnDecl {
        let decl = NativeFnDecl {
            name: function.name.clone(),
            id: NativeFnId(self.fns.len() as u32),
            param_names: function.param_names.clone(),
        };
        self.fns.push(Arc::new(function));
        decl
    }
}
