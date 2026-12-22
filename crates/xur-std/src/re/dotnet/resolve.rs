//! Resolving a .NET module's assembly dependencies through a xur callback.
//!
//! `Module.load_dependencies(resolve)` walks the module's `AssemblyRef`s and, for
//! each, calls the script `resolve(name)` with the referenced assembly's simple
//! name. The callback returns an [`AssemblyLoadResult`]: `Loaded(module)` to link
//! that already-parsed module, or `Ignore` to leave the reference unresolved. Where
//! `dotnet::open` resolves dependencies from disk, this lets a script resolve them
//! from anywhere — a game bundle, an embedded resource, memory, a custom scheme.

use hao::Module;
use hao::dotnet::module::resolver::{AssemblyLoadResult as HaoLoadResult, AssemblyResolver};
use hao::error::HaoError;
use hao::prelude::AssemblyRef;
use hao::sync::Shared;
use xur_runtime::{RuntimeError, XurFn, lock};

use crate::error_text;

/// What a `load_dependencies` resolver returns for a referenced assembly — xur's
/// own, since hao's `AssemblyLoadResult::Loaded` holds a `Shared<Module>` a script
/// can't build. Reflected (registered with `reflect_type`), so scripts construct
/// `dotnet::AssemblyLoadResult::Loaded(..)` / `::Ignore`.
#[derive(facet::Facet)]
#[repr(u8)]
pub(crate) enum AssemblyLoadResult {
    /// Load and link the assembly from this already-parsed module (e.g. from
    /// `dotnet::parse(bytes)`). The module is consumed — its handle is emptied.
    Loaded(super::DotnetModule),
    /// Leave the reference unresolved and carry on.
    Ignore,
}

/// The resolver callback: `fn(assembly_name: str) -> AssemblyLoadResult`.
type Resolver = XurFn<fn(String) -> AssemblyLoadResult>;

/// A [`hao`] assembly resolver that defers each lookup to a xur function. Lives only
/// for the duration of one `load_dependencies` call.
struct XurAssemblyResolver<'a> {
    resolve: &'a Resolver,
    /// Assemblies already resolved this call, so each is asked for once and shared
    /// between references to it (mirrors `PathAssemblyResolver`). Essential: a
    /// `Loaded` module is consumed, so the callback must never be asked twice.
    cache: Vec<(String, Shared<Module>)>,
    /// The first error raised by the callback, kept so the call can surface the
    /// real xur error rather than a hao sentinel.
    error: Option<RuntimeError>,
}

impl std::fmt::Debug for XurAssemblyResolver<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("XurAssemblyResolver")
            .finish_non_exhaustive()
    }
}

/// A sentinel hao error used to abort `load_dependencies` when the real cause is a
/// xur error stashed in `self.error`; the message is replaced before surfacing.
fn aborted() -> HaoError {
    HaoError::NotFound("resolver callback failed".into())
}

impl AssemblyResolver for XurAssemblyResolver<'_> {
    fn load(&mut self, reference: &AssemblyRef) -> hao::error::Result<HaoLoadResult> {
        let assembly_name = reference.name.as_str();
        if let Some((_, module)) = self.cache.iter().find(|(n, _)| n == assembly_name) {
            return Ok(HaoLoadResult::Loaded(module.clone()));
        }

        // Ask the script what to do with this reference.
        let result = match self.resolve.call(assembly_name.to_owned()) {
            Ok(r) => r,
            Err(e) => {
                self.error = Some(e);
                return Err(aborted());
            }
        };
        let dotnet_module = match result {
            AssemblyLoadResult::Ignore => return Ok(HaoLoadResult::Ignore),
            AssemblyLoadResult::Loaded(m) => m,
        };

        // Move the module out of its `Arc<Mutex<_>>` into the bare `Shared<Module>`
        // hao links as the dependency (`hao::Module` isn't `Clone`); the returned
        // handle is left empty.
        let module = Shared::new(std::mem::take(&mut *lock(&dotnet_module.0)));
        self.cache.push((assembly_name.to_owned(), module.clone()));
        // Resolve the dependency's own dependencies through the same callback.
        module.load_dependencies(self)?;
        Ok(HaoLoadResult::Loaded(module))
    }
}

/// `Module.load_dependencies(resolve)` — resolve every assembly reference by calling
/// `resolve(name)`, which returns an [`AssemblyLoadResult`]. On success returns the
/// module (for chaining); on failure returns `Err` — resolving arbitrary dependencies
/// routinely hits an empty/invalid module, which a script can handle. A typed callback
/// ([`XurFn`]): it carries its own invocation handle, so this needs no `Context`.
pub(super) fn load_dependencies(
    module: super::DotnetModule,
    resolve: Resolver,
) -> Result<super::DotnetModule, String> {
    let mut resolver = XurAssemblyResolver {
        resolve: &resolve,
        cache: Vec::new(),
        error: None,
    };
    // The callback is script code and may use this module's handle, so the
    // module is moved out of its lock for the walk and put back afterwards.
    // While the walk runs the handle reads as an empty module.
    let taken = std::mem::take(&mut *lock(&module.0));
    let result = taken.load_dependencies(&mut resolver);
    *lock(&module.0) = taken;
    match result {
        Ok(()) => Ok(module),
        // A xur error in the callback wins over the hao sentinel; otherwise it is a
        // genuine hao failure (e.g. the returned module was empty/invalid).
        Err(e) => Err(resolver
            .error
            .take()
            .map(|err| err.to_string())
            .unwrap_or_else(|| error_text(e))),
    }
}
