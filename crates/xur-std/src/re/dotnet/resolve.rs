//! Resolving a .NET module's assembly dependencies through a xur callback.
//!
//! `Module.load_dependencies(resolve)` walks the module's `AssemblyRef`s and, for
//! each, calls the script `resolve(name)` with the referenced assembly's simple
//! name. The callback returns an [`AssemblyLoadResult`]: `Loaded(module)` to link
//! that already-parsed module, or `Ignore` to leave the reference unresolved. Where
//! `dotnet::open` resolves dependencies from disk, this lets a script resolve them
//! from anywhere — a game bundle, an embedded resource, memory, a custom scheme.
//!
//! hao resolves eagerly and synchronously inside `Module::load_dependencies`, so the
//! callback runs during this native call: the resolver borrows the live `Context`
//! and never stores the function value past the call.

use hao::Module;
use hao::dotnet::module::resolver::{AssemblyLoadResult as HaoLoadResult, AssemblyResolver};
use hao::error::HaoError;
use hao::sync::Shared;
use xur_runtime::convert::{ConvertCx, from_value};
use xur_runtime::registry::Context;
use xur_runtime::{RunResult, RuntimeError, Value};

use crate::error_text;

/// What a `load_dependencies` resolver returns for a referenced assembly — xur's
/// own, since hao's `AssemblyLoadResult::Loaded` holds a `Shared<Module>` a script
/// can't build. Reflected (registered with `shape_type`), so scripts construct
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

/// A [`hao`] assembly resolver that defers each lookup to a xur function. Lives only
/// for the duration of one `load_dependencies` native call.
struct XurAssemblyResolver<'a> {
    cx: &'a mut dyn Context,
    /// The script function: `fn(assembly_name: str) -> AssemblyLoadResult`.
    callback: &'a Value,
    /// Assemblies already resolved this call, so each is asked for once and shared
    /// between references to it (mirrors `PathAssemblyResolver`). Essential: a
    /// `Loaded` module is consumed, so the callback must never be asked twice.
    cache: Vec<(String, Shared<Module>)>,
    /// The first error raised by the callback (or by converting its result), kept
    /// so the native call can surface the real xur error rather than a hao sentinel.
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
    fn load(&mut self, assembly_name: &str) -> hao::error::Result<HaoLoadResult> {
        if let Some((_, module)) = self.cache.iter().find(|(n, _)| n == assembly_name) {
            return Ok(HaoLoadResult::Loaded(module.clone()));
        }

        // Ask the script what to do with this reference.
        let returned = match self.cx.call(self.callback, &[Value::str(assembly_name)]) {
            Ok(v) => v,
            Err(e) => {
                self.error = Some(e);
                return Err(aborted());
            }
        };
        let conv: &dyn ConvertCx = &*self.cx;
        let result: AssemblyLoadResult = match from_value(conv, &returned) {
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
        let module = Shared::new(std::mem::take(&mut *dotnet_module.0.lock().unwrap()));
        self.cache.push((assembly_name.to_owned(), module.clone()));
        // Resolve the dependency's own dependencies through the same callback.
        module.load_dependencies(self)?;
        Ok(HaoLoadResult::Loaded(module))
    }
}

fn module_of(v: &Value) -> RunResult<super::DotnetModule> {
    match v {
        Value::Native(o) => o
            .with(|m: &super::DotnetModule| m.clone())
            .ok_or_else(|| RuntimeError::new("expected a Module")),
        _ => Err(RuntimeError::new("expected a Module")),
    }
}

/// `Module.load_dependencies(resolve)` — resolve every assembly reference by calling
/// `resolve(name)`, which returns an [`AssemblyLoadResult`]. Returns the module for
/// chaining. Raw (not typed) because it needs the `Context` to invoke the callback.
pub(super) fn load_dependencies(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    let [this, callback] = args else {
        return Err(RuntimeError::new("`load_dependencies` takes (resolve)"));
    };
    let module = module_of(this)?;
    let mut resolver = XurAssemblyResolver {
        cx,
        callback,
        cache: Vec::new(),
        error: None,
    };
    let result = module.0.lock().unwrap().load_dependencies(&mut resolver);
    if let Err(e) = result {
        // A xur error in the callback wins over the hao sentinel; otherwise it is a
        // genuine hao failure (e.g. the returned module was empty/invalid).
        return Err(resolver
            .error
            .take()
            .unwrap_or_else(|| RuntimeError::new(error_text(e))));
    }
    Ok(this.clone())
}
