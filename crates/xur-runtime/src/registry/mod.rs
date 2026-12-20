//! Registering Rust functions and types as Xur modules.
//!
//! ```ignore
//! let mut registry = Registry::new();
//! registry
//!     .module("std::math")
//!     .function("sqrt", |x: f64| x.sqrt())
//!     .function("max", |a: i64, b: i64| a.max(b));
//! registry
//!     .module("geo")
//!     .ty::<Point>()
//!     .function("new", |x: f64, y: f64| Point { x, y }) // `Point::new(1.0, 2.0)`
//!     .method("norm", |p: &Point| p.x.hypot(p.y)) //     `p.norm()`
//!     .method_mut("scale", |p: &mut Point, k: f64| { p.x *= k; p.y *= k });
//! ```
//!
//! Any `Fn(A, B, ...) -> R` whose argument and return types implement
//! [`Facet`] can be registered: arguments are converted from Xur values and
//! the result back with [`convert`](crate::convert). Functions that need the
//! running program itself, such as `std::import`, are registered with
//! [`ModuleBuilder::raw_function`] and receive a [`Context`].
//!
//! Values of a registered type live in Xur as [`Value::Native`]: the Rust
//! value itself, shared, so methods taking `&mut self` change it in place.
//! Its fields can be read (`p.x`) and it is displayed with its `Display` or
//! `Debug` implementation.

mod attribute;
mod builder;
mod hooks;
mod into_native;
mod raw_sig;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::thread::JoinHandle;

use facet::{Def, Facet, Peek, PointerType, Shape, StructKind, StructType, Type, UserType};
use xur_resolve::{
    AttrError, AttrInput, AttributeKind, DefId, NativeFnDecl, NativeFnId, NativeModule,
    NativeProvider, NativeTypeDecl, NativeTypeId, NativeVariantDecl, NativeVariantKind, RtType,
    macros::MacroExpander,
};

use xur_span::Symbol;

use crate::convert::{Builder, ConvertCx, reflect_error};
use crate::value::NativeObject;
use crate::{AdtInfo, BuiltinType, RunResult, RuntimeError, TypeDesc, Value};

pub use builder::{
    BuiltinBuilder, ElemHint, ModuleBuilder, ReturnHint, Returns, TypeBuilder, XurType,
};
pub use into_native::{
    BuiltinRecv, BuiltinRecvMut, IntoBuiltinMethod, IntoBuiltinMethodMut, IntoNativeFn,
    IntoNativeMethod, IntoNativeMethodMut,
};
pub use raw_sig::{RawParam, RawSig};

use crate::erased::ErasedValue;
use hooks::{TypeHooks, display_from_peek, field_from_peek};

/// What a native function can ask of the running program.
pub trait Context: ConvertCx {
    /// Loads the module at `path`, relative to the file of the module
    /// making the call, and returns it as a value.
    fn import(&mut self, path: &str) -> RunResult<Value>;
    /// Formats `value` as `{}` does in format strings.
    fn display(&self, value: &Value) -> String;
    // `type_args` is inherited from `ConvertCx` (so `FromArg` conversions, which
    // only see `&dyn ConvertCx`, can read a turbofish too).
    /// Writes `text` to the program's standard output.
    fn print(&mut self, text: &str) -> RunResult<()>;
    /// Writes `text` to the program's standard error. By default this is the
    /// process's stderr; embedders can redirect it.
    fn eprint(&mut self, text: &str) -> RunResult<()> {
        use std::io::Write;
        std::io::stderr()
            .write_all(text.as_bytes())
            .map_err(|error| RuntimeError::new(format!("couldn't write to stderr: {error}")))
    }
    /// Calls a function, closure or constructor value.
    fn call(&mut self, callee: &Value, args: &[Value]) -> RunResult<Value>;
    /// Calls `f`, a function or closure taking no arguments, on a new
    /// thread; joining the thread gives its result.
    fn spawn(&mut self, f: Value) -> RunResult<JoinHandle<RunResult<Value>>>;

    // Reflection, for `std::reflect`.

    /// How the type of `value` is named in messages, e.g. `` `Point` ``.
    fn describe_type(&self, value: &Value) -> String;
    /// `item`, about to go into `list`, as the list holds it: a typed list
    /// takes only items of its type (an integer that fits converts), and an
    /// empty list of a type still to be decided takes the type of the first
    /// item it gets. Without a VM to check by, any item goes in.
    fn admit(
        &self,
        list: &std::sync::Arc<std::sync::Mutex<crate::ListData>>,
        item: Value,
    ) -> RunResult<Value> {
        let _ = list;
        Ok(item)
    }
    /// The runtime type of `value` as a type value, preserving int/float width
    /// (`reflect::type_of`).
    fn type_of(&self, value: &Value) -> RtType;
    /// The struct or enum variant `def`, or `None` if it is neither.
    fn adt_info(&self, def: DefId) -> Option<AdtInfo>;
    /// The names of the methods `value.name()` can call.
    fn methods(&self, value: &Value) -> Vec<String>;
    /// `value.name`.
    fn field(&mut self, value: &Value, name: &str) -> RunResult<Value>;
    /// A copy of the struct `value` with the field `name` set to `new`.
    fn set_field(&mut self, value: &Value, name: &str, new: Value) -> RunResult<Value>;
    /// `receiver.name(args)`.
    fn call_method(&mut self, receiver: Value, name: &str, args: &[Value]) -> RunResult<Value>;

    /// Attempts to coerce `value` into the struct or enum `target`, as
    /// `value as Type` does. Returns the coerced value, or an error if the
    /// coercion fails.
    fn try_cast(&self, value: &Value, target: DefId) -> RunResult<Value>;

    /// The integer repr value of a repr enum variant, if `def` is one.
    fn repr_value(&self, def: DefId) -> Option<i64>;

    /// Reflection data for a function, closure, or constructor value.
    fn fn_info(&self, value: &Value) -> Option<crate::FnInfo>;

    /// An opaque handle for calling xur closures from outside the normal
    /// execution path, such as from native hook callbacks. Returns `None`
    /// if the engine doesn't support it.
    fn shared_handle(&self) -> Option<Box<dyn std::any::Any + Send + Sync>> {
        None
    }

    /// The name of a definition: the variant name for an enum variant,
    /// the type name for a struct or enum.
    fn def_name(&self, _def: DefId) -> Option<String> {
        None
    }

    /// The variants of the enum `def`: `(name, variant_def, has_fields)`.
    fn enum_variants(&self, _def: DefId) -> Vec<(String, DefId, bool)> {
        Vec::new()
    }
}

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
}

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

impl NativeFn {
    pub fn call(&self, cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
        (self.call)(cx, args)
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

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    fn read(&self) -> RwLockReadGuard<'_, Inner> {
        self.inner.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, Inner> {
        self.epoch.fetch_add(1, Ordering::Release);
        self.inner.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// A counter that changes whenever the registry does. A lookup cached at
    /// one epoch is still valid while the epoch is unchanged.
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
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

    /// The native type registered under `name`, if any.
    pub fn type_id_by_name(&self, name: &str) -> Option<NativeTypeId> {
        let inner = self.read();
        inner
            .types
            .iter()
            .enumerate()
            .find_map(|(i, ty)| (ty.name == name).then_some(NativeTypeId(i as u32)))
    }

    /// The xur display name for `shape`, mapping Rust types to their xur
    /// equivalents: `String` → `str`, `Vec<u8>` → `bytes`, `Vec<T>` →
    /// `list<T>`, `Option`/`Result` with their type arguments, registered
    /// types by their xur name, and falling back to the Rust name.
    pub fn shape_xur_name(&self, shape: &'static Shape) -> String {
        if let Some(id) = self.type_of_shape(shape) {
            return self.type_name(id);
        }
        let elem = |t: &'static Shape, wrap: &str| {
            if t == u8::SHAPE {
                "bytes".to_string()
            } else {
                format!("{wrap}<{}>", self.shape_xur_name(t))
            }
        };
        // `&T`, `Box<T>`, `Arc<T>`: what they point to.
        if let Type::Pointer(PointerType::Reference(p) | PointerType::Raw(p)) = shape.ty {
            return self.shape_xur_name(p.target());
        }
        if let Def::Pointer(p) = shape.def
            && let Some(pointee) = p.pointee()
        {
            return self.shape_xur_name(pointee);
        }
        // Tuples: `(str, i64)`.
        if let Type::User(UserType::Struct(StructType {
            kind: StructKind::Tuple,
            fields,
            ..
        })) = shape.ty
        {
            let items: Vec<_> = fields
                .iter()
                .map(|f| self.shape_xur_name(f.shape()))
                .collect();
            return format!("({})", items.join(", "));
        }
        match shape.def {
            Def::Option(o) => return format!("Option<{}>", self.shape_xur_name(o.t())),
            Def::Result(r) => {
                return format!(
                    "Result<{}, {}>",
                    self.shape_xur_name(r.t()),
                    self.shape_xur_name(r.e())
                );
            }
            Def::List(l) => return elem(l.t(), "list"),
            Def::Array(a) => return elem(a.t(), "list"),
            Def::Slice(sl) => return elem(sl.t(), "list"),
            Def::Set(set) => return format!("list<{}>", self.shape_xur_name(set.t())),
            Def::Map(m) => {
                return format!(
                    "map<{}, {}>",
                    self.shape_xur_name(m.k()),
                    self.shape_xur_name(m.v())
                );
            }
            _ => {}
        }
        match shape.type_identifier {
            "String" | "str" => "str".into(),
            ident => ident.into(),
        }
    }

    /// The display name of a [`TypeDesc`]. A named union with more than
    /// [`ALIAS_INLINE_MAX`] options shows its name.
    pub fn type_desc_name(&self, desc: &TypeDesc) -> String {
        match desc {
            TypeDesc::Shape(shape) => self.shape_xur_name(shape),
            TypeDesc::Name(name) => (*name).into(),
            TypeDesc::Generic(name, args) => {
                let args: Vec<_> = args.iter().map(|a| self.type_desc_name(a)).collect();
                format!("{name}<{}>", args.join(", "))
            }
            TypeDesc::Tuple(items) => {
                let items: Vec<_> = items.iter().map(|a| self.type_desc_name(a)).collect();
                format!("({})", items.join(", "))
            }
            TypeDesc::Alias(name, options) if options.len() > ALIAS_INLINE_MAX => (*name).into(),
            TypeDesc::Alias(_, options) | TypeDesc::Union(options) => {
                let options: Vec<_> = options.iter().map(|a| self.type_desc_name(a)).collect();
                options.join(" | ")
            }
            TypeDesc::Fn { params, ret } => {
                let params: Vec<_> = params.iter().map(|a| self.type_desc_name(a)).collect();
                format!("fn({}) -> {}", params.join(", "), self.type_desc_name(ret))
            }
            TypeDesc::Callback { ret } => match **ret {
                TypeDesc::Unknown => "fn".into(),
                ref ret => format!("fn(..) -> {}", self.type_desc_name(ret)),
            },
            TypeDesc::Param(name) => (*name).into(),
            TypeDesc::Native(id) => self.type_name(*id),
            TypeDesc::Applied(base, args) => {
                let args: Vec<_> = args.iter().map(|a| self.type_desc_name(a)).collect();
                format!("{}<{}>", self.type_desc_name(base), args.join(", "))
            }
            TypeDesc::Never => "!".into(),
            TypeDesc::Unknown => "_".into(),
        }
    }

    /// The return-type Shape of a native function (from its typed signature
    /// or a [`ReturnHint::Shape`] hint). Returns `None` for raw functions
    /// with no hint or an [`XurType`] hint.
    pub fn native_return_shape(&self, id: NativeFnId) -> Option<&'static Shape> {
        let f = self.function(id);
        if let Some(sig) = &f.signature {
            return Some(sig.ret);
        }
        match f.return_hint {
            Some(ReturnHint::Shape(s)) => Some(s),
            _ => None,
        }
    }

    /// The xur type name of a native function's return type, if known.
    pub fn native_return_name(&self, id: NativeFnId) -> Option<String> {
        let f = self.function(id);
        if let Some(sig) = &f.raw_sig {
            return Some(
                sig.ret
                    .as_ref()
                    .map_or_else(|| "()".into(), |t| self.type_desc_name(t)),
            );
        }
        if let Some(sig) = &f.signature {
            return Some(self.type_desc_name(&sig.ret_type));
        }
        match f.return_hint {
            Some(ReturnHint::Shape(s)) => Some(self.shape_xur_name(s)),
            Some(ReturnHint::Xur(xur)) => Some(self.xur_type_name(xur)),
            None => None,
        }
    }

    fn xur_type_name(&self, ty: XurType) -> String {
        match ty {
            XurType::Ptr(Some(inner)) => format!("*{}", self.shape_xur_name(inner)),
            XurType::Ptr(None) => "ptr".into(),
            XurType::List(None) => "list".into(),
            XurType::List(Some(hint)) => format!("list<{}>", self.elem_hint_name(hint)),
            XurType::Map(None, None) => "map".into(),
            XurType::Map(Some(k), Some(v)) => {
                format!(
                    "map<{}, {}>",
                    self.shape_xur_name(k),
                    self.shape_xur_name(v)
                )
            }
            XurType::Map(Some(k), None) => format!("map<{}, _>", self.shape_xur_name(k)),
            XurType::Map(None, Some(v)) => format!("map<_, {}>", self.shape_xur_name(v)),
            XurType::Named(name, []) => (*name).into(),
            XurType::Named(name, params) => {
                let args: Vec<_> = params.iter().map(|h| self.elem_hint_name(*h)).collect();
                format!("{name}<{}>", args.join(", "))
            }
            XurType::Record => "record".into(),
            XurType::Module => "module".into(),
            XurType::Unit => "()".into(),
        }
    }

    /// Sets the return-type hint on a raw function registered without a
    fn elem_hint_name(&self, hint: ElemHint) -> String {
        match hint {
            ElemHint::Shape(s) => self.shape_xur_name(s),
            ElemHint::Name(n) => n.into(),
            ElemHint::Param(n) => format!("T{n}"),
        }
    }

    /// full signature, for LSP inlay hints.
    pub(super) fn set_return_hint(&self, id: NativeFnId, hint: ReturnHint) {
        self.with_fn_mut(id, |f| f.return_hint = Some(hint));
    }

    /// Changes a function while it's being registered.
    pub(super) fn with_fn_mut(&self, id: NativeFnId, change: impl FnOnce(&mut NativeFn)) {
        let mut inner = self.write();
        let slot = &mut inner.fns[id.0 as usize];
        change(Arc::get_mut(slot).expect("changed during registration"));
    }

    /// Extract the xur name of the `index`th type parameter from a generic
    /// Shape: for `Result<T, E>`, index 0 → T, index 1 → E; for `Option<T>`,
    /// index 0 → T.
    pub fn shape_type_param(&self, shape: &'static Shape, index: usize) -> Option<String> {
        if let Ok(r) = shape.def.into_result() {
            return match index {
                0 => Some(self.shape_xur_name(r.t())),
                1 => Some(self.shape_xur_name(r.e())),
                _ => None,
            };
        }
        if let Ok(o) = shape.def.into_option() {
            return (index == 0).then(|| self.shape_xur_name(o.t()));
        }
        None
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

    /// Reads field `name` of a native object.
    pub fn field(
        &self,
        cx: &dyn ConvertCx,
        object: &NativeObject,
        name: &str,
    ) -> Option<RunResult<Value>> {
        object.with_peek(|peek| field_from_peek(cx, peek, name))
    }

    /// Formats a native object with its `Display`, or else `Debug`.
    /// A native object's `Display`, or its Xur type name in angle brackets
    /// when the Rust type has no `Display` (`<AnyImage>`), rather than a
    /// debug dump.
    pub fn display(&self, object: &NativeObject) -> String {
        object
            .with_peek(display_from_peek)
            .unwrap_or_else(|| format!("<{}>", self.type_name(object.ty)))
    }

    /// Whether two native objects are equal by their Rust `PartialEq`.
    pub fn native_eq(&self, a: &NativeObject, b: &NativeObject) -> bool {
        if a.ty != b.ty {
            return false;
        }
        if std::ptr::eq(a, b) {
            return true;
        }
        a.with_peek(|a| b.with_peek(|b| a == b))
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
            .with_peek(ErasedValue::clone_from_peek)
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
    pub fn expand(&self, path: &[String]) -> NativeModule {
        let (module, init) = {
            let mut inner = self.write();
            let module = inner
                .find(path)
                .unwrap_or_else(|| panic!("no native module `{}`", path.join("::")));
            (module, inner.modules[module].init.take())
        };
        // The initializer registers through the builder, which locks.
        if let Some(init) = init {
            init(&mut ModuleBuilder::new(self, module));
        }
        self.read().decl(module)
    }

    pub fn add_fn(
        &self,
        name: &str,
        signature: Option<Signature>,
        param_names: Vec<String>,
        call: Box<CallFn>,
    ) -> NativeFnDecl {
        self.write().add_fn(name, signature, param_names, call)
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

    fn add_fn(
        &mut self,
        name: &str,
        signature: Option<Signature>,
        param_names: Vec<String>,
        call: Box<CallFn>,
    ) -> NativeFnDecl {
        let id = NativeFnId(self.fns.len() as u32);
        self.fns.push(Arc::new(NativeFn {
            name: name.to_owned(),
            signature,
            return_hint: None,
            raw_sig: None,
            param_names: param_names.clone(),
            call,
        }));
        NativeFnDecl {
            name: name.to_owned(),
            id,
            param_names,
        }
    }
}

impl NativeProvider for Registry {
    fn modules(&self) -> Vec<NativeModule> {
        self.decls()
    }

    fn expand(&self, path: &[String]) -> NativeModule {
        Registry::expand(self, path)
    }

    fn macro_expander(&self, path: &[&str]) -> Option<Arc<dyn MacroExpander>> {
        if path.is_empty() {
            return None;
        }
        let (module_path, macro_name) = path.split_at(path.len() - 1);
        let macro_name = macro_name[0];

        // Walk the module tree, expanding lazy modules along the way.
        // Each lock is acquired and released before the next to avoid
        // deadlocking when a lazy init needs a write lock.
        let mut module: Option<usize> = None;
        for name in module_path {
            let idx = {
                let inner = self.read();
                let siblings = match module {
                    Some(parent) => &inner.modules[parent].children,
                    None => &inner.roots,
                };
                siblings
                    .iter()
                    .find(|&&m| inner.modules[m].name == *name)
                    .copied()?
            };

            let init = self.write().modules[idx].init.take();
            if let Some(init) = init {
                init(&mut ModuleBuilder::new(self, idx));
            }
            module = Some(idx);
        }

        let parent = module?;
        self.read().modules[parent].macros.get(macro_name).cloned()
    }

    fn attribute_kind(&self, path: &[&str]) -> Option<AttributeKind> {
        let name = *path.last()?;
        let inner = self.read();
        inner
            .modules
            .iter()
            .find_map(|m| m.attributes.get(name).map(|spec| spec.kind))
    }

    fn parse_attribute(
        &self,
        path: &[&str],
        input: &AttrInput,
    ) -> Option<Result<Arc<dyn std::any::Any + Send + Sync>, AttrError>> {
        let name = *path.last()?;
        // Clone the parser so the lock is released before parsing.
        let parse = {
            let inner = self.read();
            inner
                .modules
                .iter()
                .find_map(|m| m.attributes.get(name).map(|spec| spec.parse.clone()))?
        };
        Some(parse(input))
    }

    fn register_enum_builtins(&self, enum_def: DefId) -> Vec<NativeFnDecl> {
        vec![
            self.add_fn(
                "from_str",
                None,
                vec!["name".into()],
                Box::new({
                    let def = enum_def;
                    move |cx, args| enum_from_str(cx, def, args)
                }),
            ),
            self.add_fn(
                "len",
                None,
                Vec::new(),
                Box::new({
                    let def = enum_def;
                    move |cx, args| enum_len(cx, def, args)
                }),
            ),
            self.add_fn(
                "values",
                None,
                Vec::new(),
                Box::new({
                    let def = enum_def;
                    move |cx, args| enum_values(cx, def, args)
                }),
            ),
        ]
    }
}

fn enum_from_str(cx: &mut dyn Context, enum_def: DefId, args: &[Value]) -> RunResult<Value> {
    let [Value::Str(name)] = args else {
        return Err(RuntimeError::new("`from_str` takes a string"));
    };
    let lang = cx.lang();
    for (vname, vdef, has_fields) in cx.enum_variants(enum_def) {
        if vname == name.as_ref() && !has_fields {
            return Ok(Value::adt(lang.some, vec![Value::adt(vdef, vec![])]));
        }
    }
    Ok(Value::adt(lang.none, vec![]))
}

fn enum_len(cx: &mut dyn Context, enum_def: DefId, args: &[Value]) -> RunResult<Value> {
    if !args.is_empty() {
        return Err(RuntimeError::new("`len` takes no arguments"));
    }
    Ok(Value::int(cx.enum_variants(enum_def).len() as i64))
}

fn enum_values(cx: &mut dyn Context, enum_def: DefId, args: &[Value]) -> RunResult<Value> {
    if !args.is_empty() {
        return Err(RuntimeError::new("`values` takes no arguments"));
    }
    let values: Vec<Value> = cx
        .enum_variants(enum_def)
        .into_iter()
        .filter(|(_, _, has_fields)| !has_fields)
        .map(|(_, vdef, _)| Value::adt(vdef, vec![]))
        .collect();
    Ok(Value::list(values))
}
