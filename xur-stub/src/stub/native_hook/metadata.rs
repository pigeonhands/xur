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

use hao::dotnet::entries::{Entry, Method};
use hao::dotnet::module::resolver::PathAssemblyResolver;
use hao::dotnet::signature::TypeSig;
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
        let method = self.find(method)?;
        let method = method.get();
        let signature = method.native_signature().map_err(|e| e.to_string())?;
        let declared = &method.signature;
        // Mono passes a static method's first argument, if it is an object,
        // where an instance method's `this` goes: before the pointer to
        // return a struct through.
        if on_mono
            && !declared.has_this()
            && declared.params.first().is_some_and(TypeSig::is_reference)
        {
            return Signature::builder()
                .conv(signature.conv())
                .args(signature.args().iter().cloned())
                .ret(signature.ret().clone())
                .this_before_hidden_return()
                .build()
                .map_err(|e| e.to_string());
        }
        Ok(signature)
    }

    /// The type of the value `method` returns a `ref` to; `None` for a method
    /// that returns none, and one whose metadata can't be read.
    #[cfg(feature = "mono")]
    fn behind_returned_ref(&mut self, method: &ManagedMethod) -> Option<Type> {
        let method = self.find(method).ok()?;
        let method = method.get();
        // `ref readonly` is a `ref` with a modifier.
        let TypeSig::ByRef(value) = method.signature.ret.unmodified() else {
            return None;
        };
        value.native_type().ok()
    }

    fn find(&mut self, method: &ManagedMethod) -> Result<Entry<Method>, String> {
        self.resolver
            .find_method(
                &method.assembly,
                &method.type_name,
                &method.method,
                method.param_count,
            )
            .map_err(|error| error.to_string())
    }
}

/// [`Metadata::behind_returned_ref`] from this game's assemblies.
#[cfg(feature = "mono")]
pub(crate) fn behind_returned_ref(method: &ManagedMethod) -> Option<Type> {
    xur_runtime::lock(this_games()).behind_returned_ref(method)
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
