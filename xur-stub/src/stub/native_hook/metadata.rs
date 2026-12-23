//! A managed method's native signature, read from its assembly's metadata.
//!
//! A method pointer a script resolved by name (`rt.method(..)`,
//! `rt.find_method(..)`) remembers that name as a [`ManagedMethod`]. Hooking
//! it then needs no declared signature: the method's assembly is loaded from
//! the game's folders with hao, and [`hao`'s native
//! signature](hao::dotnet::native_signature) of the method is the hook's.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use hao::dotnet::entries::AssemblyRef;
use hao::dotnet::module::resolver::{AssemblyLoadResult, AssemblyResolver, PathAssemblyResolver};
use hao::dotnet::signature::{PrimitiveType, TypeSig};
/// A managed method, by the names a script resolved it with.
pub(crate) use hao_runtime::ManagedMethodName as ManagedMethod;
use hooking::native::Signature;
#[cfg(feature = "mono")]
use hooking::native::Type;

/// `method`, kept for the life of the process: method pointers hold it by
/// reference and are `Copy`. Each distinct method is kept once.
pub(crate) fn intern(method: ManagedMethod) -> &'static ManagedMethod {
    static INTERNED: Mutex<Option<HashSet<&'static ManagedMethod>>> = Mutex::new(None);
    let mut interned = xur_runtime::lock(&INTERNED);
    let interned = interned.get_or_insert_with(HashSet::new);
    if let Some(existing) = interned.get(&method) {
        return existing;
    }
    let method: &'static ManagedMethod = Box::leak(Box::new(method));
    interned.insert(method);
    method
}

/// Loads assemblies and finds methods' signatures in them.
pub(crate) struct Metadata {
    resolver: PathAssemblyResolver,
}

impl Metadata {
    /// Metadata from the assemblies in `search_paths`, searched in order.
    pub(crate) fn new(search_paths: Vec<PathBuf>) -> Self {
        let mut resolver = PathAssemblyResolver::with_search_paths(search_paths);
        resolver.ignore_missing = true;
        Self { resolver }
    }

    /// Metadata from this game's assemblies: the folders beside the
    /// executable, as [`PathAssemblyResolver::for_game`] finds them.
    fn for_this_game() -> Self {
        let game_dir = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(PathBuf::from))
            .unwrap_or_default();
        Self::new(PathAssemblyResolver::for_game(&game_dir).search_paths)
    }

    /// The native signature `method`'s compiled code is called with, on Mono
    /// if `on_mono` and on CoreCLR otherwise, or why there is none.
    pub(crate) fn native_signature(
        &mut self,
        method: &ManagedMethod,
        on_mono: bool,
    ) -> Result<Signature, String> {
        let shape = self.shape(method)?;
        // Mono passes a static method's first argument, if it is an object,
        // where an instance method's `this` goes: before the pointer to
        // return a struct through.
        if on_mono && !shape.is_instance && shape.references.first() == Some(&true) {
            return Signature::builder()
                .conv(shape.signature.conv())
                .args(shape.signature.args().iter().cloned())
                .ret(shape.signature.ret().clone())
                .this_before_hidden_return()
                .build()
                .map_err(|e| e.to_string());
        }
        Ok(shape.signature)
    }

    /// What `method` takes and returns, or why that can't be told.
    pub(crate) fn shape(&mut self, method: &ManagedMethod) -> Result<ManagedShape, String> {
        let reference = AssemblyRef {
            name: method.assembly.clone(),
            ..AssemblyRef::default()
        };
        let module = match self.resolver.load(&reference) {
            Ok(AssemblyLoadResult::Loaded(module)) => module,
            Ok(AssemblyLoadResult::Ignore) => {
                return Err(format!(
                    "assembly `{}` not found beside the game",
                    method.assembly
                ));
            }
            Err(e) => return Err(format!("loading assembly `{}`: {e}", method.assembly)),
        };
        // `Outer+Inner`: find the outer type, then each nested one.
        let mut names = method.type_name.split(['+', '/']);
        let outer = names.next().unwrap_or_default();
        let (namespace, name) = outer.rsplit_once('.').unwrap_or(("", outer));
        let mut ty = module.resolve_type(namespace, name).ok_or_else(|| {
            format!(
                "type `{}` not found in `{}`",
                method.type_name, method.assembly
            )
        })?;
        for nested in names {
            let found = ty
                .get()
                .nested_types
                .iter()
                .find(|inner| inner.get().name == nested)
                .cloned();
            ty = found.ok_or_else(|| format!("type `{}` not found", method.type_name))?;
        }
        let ty = ty.get();
        let mut candidates = ty.methods.iter().filter(|candidate| {
            let candidate = candidate.get();
            candidate.name == method.method
                && method
                    .param_count
                    .is_none_or(|count| candidate.signature.params.len() == count)
        });
        let found = candidates
            .next()
            .ok_or_else(|| format!("method `{method}` not found in its type's metadata"))?;
        if candidates.next().is_some() {
            return Err(format!(
                "`{method}` has overloads: resolve it with find_method and a parameter count"
            ));
        }
        let found = found.get();
        let signature = found.native_signature().map_err(|e| e.to_string())?;
        Ok(ManagedShape {
            signature,
            is_instance: found.signature.has_this(),
            references: found.signature.params.iter().map(is_reference).collect(),
            #[cfg(feature = "mono")]
            passed_to_invoke: found
                .signature
                .params
                .iter()
                .map(passed_to_invoke)
                .collect(),
            returns_reference: is_reference(&found.signature.ret),
            #[cfg(feature = "mono")]
            behind_returned_ref: behind_ref(&found.signature.ret)
                .and_then(|value| value.native_type().ok()),
        })
    }
}

/// What a method takes and returns, as its metadata declares it.
pub(crate) struct ManagedShape {
    /// The native signature of the method's compiled code: `this` first for
    /// an instance method. It is CoreCLR's:
    /// [`native_signature`](Metadata::native_signature) gives Mono's.
    pub(crate) signature: Signature,
    /// Whether the method takes a `this`.
    pub(crate) is_instance: bool,
    /// Whether each declared parameter (not counting `this`) is a reference
    /// to an object, and not a value.
    pub(crate) references: Vec<bool>,
    /// How a runtime's own invoke of the method takes each declared
    /// parameter.
    #[cfg(feature = "mono")]
    pub(crate) passed_to_invoke: Vec<PassedToInvoke>,
    /// Whether the method returns a reference to an object.
    #[cfg_attr(not(feature = "mono"), allow(dead_code))]
    pub(crate) returns_reference: bool,
    /// The type of the value the method returns a `ref` to, if it does.
    #[cfg(feature = "mono")]
    pub(crate) behind_returned_ref: Option<Type>,
}

/// How an invoke that takes an array of pointers takes one argument.
#[cfg(feature = "mono")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PassedToInvoke {
    /// As a pointer to the value.
    ByAddress,
    /// As the pointer the argument itself is: an object, a `ref`, a `T*`.
    AsItself,
    /// Not at all: a function pointer, a type parameter.
    Unsupported,
}

#[cfg(feature = "mono")]
fn passed_to_invoke(ty: &TypeSig) -> PassedToInvoke {
    match ty {
        TypeSig::Primitive(_) | TypeSig::GenericInst { .. } if is_reference(ty) => {
            PassedToInvoke::AsItself
        }
        TypeSig::Primitive(_) | TypeSig::GenericInst { .. } | TypeSig::ValueType(_) => {
            PassedToInvoke::ByAddress
        }
        TypeSig::Class(_)
        | TypeSig::SzArray(_)
        | TypeSig::Array { .. }
        | TypeSig::Ptr(_)
        | TypeSig::ByRef(_) => PassedToInvoke::AsItself,
        TypeSig::Modified { ty, .. } | TypeSig::Pinned(ty) => passed_to_invoke(ty),
        TypeSig::Var(_) | TypeSig::MVar(_) | TypeSig::FnPtr(_) => PassedToInvoke::Unsupported,
    }
}

/// The type of the value a `ref` of type `ty` leads to; `None` for any other
/// type.
#[cfg(feature = "mono")]
fn behind_ref(ty: &TypeSig) -> Option<&TypeSig> {
    match ty {
        TypeSig::ByRef(value) => Some(value),
        // `ref readonly` is a `ref` with a modifier.
        TypeSig::Modified { ty, .. } | TypeSig::Pinned(ty) => behind_ref(ty),
        TypeSig::Primitive(_)
        | TypeSig::Class(_)
        | TypeSig::ValueType(_)
        | TypeSig::SzArray(_)
        | TypeSig::Array { .. }
        | TypeSig::GenericInst { .. }
        | TypeSig::Ptr(_)
        | TypeSig::Var(_)
        | TypeSig::MVar(_)
        | TypeSig::FnPtr(_) => None,
    }
}

/// Whether a value of type `ty` is a reference to an object on the heap.
fn is_reference(ty: &TypeSig) -> bool {
    match ty {
        TypeSig::Primitive(primitive) => {
            matches!(primitive, PrimitiveType::String | PrimitiveType::Object)
        }
        TypeSig::Class(_) | TypeSig::SzArray(_) | TypeSig::Array { .. } => true,
        TypeSig::GenericInst { generic, .. } => is_reference(generic),
        TypeSig::Modified { ty, .. } | TypeSig::Pinned(ty) => is_reference(ty),
        // A type parameter is one only where it is instantiated over one,
        // which the metadata of the method alone doesn't say.
        TypeSig::ValueType(_)
        | TypeSig::Ptr(_)
        | TypeSig::ByRef(_)
        | TypeSig::Var(_)
        | TypeSig::MVar(_)
        | TypeSig::FnPtr(_) => false,
    }
}

/// [`Metadata::shape`] from this game's assemblies.
#[cfg(feature = "mono")]
pub(crate) fn shape(method: &ManagedMethod) -> Result<ManagedShape, String> {
    xur_runtime::lock(this_games()).shape(method)
}

/// This game's metadata, loaded once and kept.
fn this_games() -> &'static Mutex<Metadata> {
    static METADATA: OnceLock<Mutex<Metadata>> = OnceLock::new();
    METADATA.get_or_init(|| Mutex::new(Metadata::for_this_game()))
}

/// Whether the attached runtime is Mono.
pub(crate) fn is_on_mono() -> bool {
    crate::stub::managed::runtime()
        .is_ok_and(|runtime| runtime.backend() == hao_runtime::Backend::Mono)
}

/// [`Metadata::native_signature`] from this game's assemblies, loaded once
/// and kept, on the attached runtime.
pub(crate) fn native_signature(method: &ManagedMethod) -> Result<Signature, String> {
    xur_runtime::lock(this_games()).native_signature(method, is_on_mono())
}

/// What [`hook`] did.
pub(crate) enum FromMetadata {
    /// Hooked the method, with its signature from metadata: the applied
    /// hook.
    Hooked(Box<super::declared::InstalledHook>),
    /// The method has no signature in metadata to hook it with (why was
    /// logged): hook it through the registers instead.
    NoSignature,
}

/// Hooks the managed method at `address` (if a script resolved it by name,
/// `method`) with its native signature from metadata, running
/// `callback` as `mode` says. `entered_from` is the kind of code the method
/// is. Fails if the callback's declared parameters don't fit that signature.
pub(crate) fn hook(
    address: usize,
    method: Option<&'static ManagedMethod>,
    callback: &xur_runtime::XurCallback,
    mode: super::declared::Mode,
    entered_from: super::EnteredFrom,
) -> Result<FromMetadata, String> {
    let Some(method) = method else {
        return Ok(FromMetadata::NoSignature);
    };
    let signature = match native_signature(method) {
        Ok(signature) => signature,
        Err(why) => {
            tracing::debug!(
                "{method}: no signature from metadata ({why}); hooking through the registers"
            );
            return Ok(FromMetadata::NoSignature);
        }
    };
    let hook = super::declared::DeclaredHook::from_signature(callback.clone(), mode, &signature)
        .map_err(|why| format!("{method}: {why}"))?
        .entered_from(entered_from)
        .of_method(Some(method));
    super::declared::apply(address as *mut u8, hook)
        .map(Box::new)
        .map(FromMetadata::Hooked)
}

#[cfg(test)]
mod tests;
