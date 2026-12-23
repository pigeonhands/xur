//! A managed method that is hooked, and the signature the runtime says its
//! compiled code has.
//!
//! Hooking a method pointer needs no declared signature: the runtime knows
//! which method the code at an address is, and how it is called
//! ([`hao_runtime::native_signature`]). A pointer a script resolved by name
//! (`rt.method(..)`, `rt.find_method(..)`) also remembers that name as a
//! [`ManagedMethod`], for messages and for calls by name.

use std::collections::HashSet;
use std::sync::Mutex;

/// A managed method, by the names a script resolved it with.
pub(crate) use hao_runtime::ManagedMethodName as ManagedMethod;
use hooking::native::Signature;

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

/// Whether the attached runtime is Mono.
pub(crate) fn is_on_mono() -> bool {
    crate::stub::managed::runtime()
        .is_ok_and(|runtime| runtime.backend() == hao_runtime::Backend::Mono)
}

/// The native signature of the method with compiled code at `code`, or why
/// the attached runtime gives none.
pub(crate) fn native_signature(code: usize) -> Result<Signature, String> {
    crate::stub::managed::runtime()
        .map_err(|error| error.to_string())?
        .native_signature(code)
        .map_err(|error| error.to_string())
}

/// What [`hook`] did.
pub(crate) enum Hooked {
    /// Hooked the method, with the signature the runtime says it has: the
    /// applied hook.
    AsTheRuntimeSays(Box<super::declared::InstalledHook>),
    /// The runtime gave no signature to hook it with (why was logged): hook
    /// it with the one the callback's own types describe.
    NoSignature,
}

/// Hooks the managed method with code at `address` (`method`, if a script
/// resolved it by name) with the signature the runtime says it has, running
/// `callback` as `mode` says. `entered_from` is the kind of code the method
/// is. Fails if the callback's declared parameters don't fit that signature.
pub(crate) fn hook(
    address: usize,
    method: Option<&'static ManagedMethod>,
    callback: &xur_runtime::XurCallback,
    mode: super::declared::Mode,
    entered_from: super::EnteredFrom,
) -> Result<Hooked, String> {
    let name = || match method {
        Some(method) => method.to_string(),
        None => format!("the method at {address:#x}"),
    };
    let signature = match native_signature(address) {
        Ok(signature) => signature,
        Err(why) => {
            tracing::debug!(
                "{}: no signature from the runtime ({why}); hooking with the callback's own types",
                name()
            );
            return Ok(Hooked::NoSignature);
        }
    };
    let hook = super::declared::DeclaredHook::from_signature(callback.clone(), mode, &signature)
        .map_err(|why| format!("{}: {why}", name()))?
        .entered_from(entered_from)
        .of_method(method);
    super::declared::apply(address as *mut u8, hook)
        .map(Box::new)
        .map(Hooked::AsTheRuntimeSays)
}

#[cfg(test)]
mod tests;
