//! Importing a type, signature, method or field that belongs to another
//! loaded module into this one, so it can be referenced here. Each locks both
//! modules (the two are locked in a fixed order so two scripts importing in
//! opposite directions can't deadlock) and rejects a module importing from
//! itself.

use std::sync::Arc;

use hao::Module;
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{OneOf, lock};

use super::args::TypeArg;
use super::types::{
    DotnetField, DotnetMethodEntry, DotnetModule, DotnetToken, DotnetTypeRef, DotnetTypeSig,
};
use crate::error_text;

/// Runs `step` with both the target module (into which things are imported)
/// and the source module locked. The two mutexes are locked low-address first,
/// so opposite-direction imports can't deadlock. A module importing from
/// itself is rejected: the single mutex can't be locked twice, and there is
/// nothing foreign to import.
fn with_two_modules<R>(
    target: &DotnetModule,
    source: &DotnetModule,
    step: impl FnOnce(&mut Module, &Module) -> Result<R, String>,
) -> Result<R, String> {
    if Arc::ptr_eq(&target.0, &source.0) {
        return Err("a module can't import from itself".to_owned());
    }
    // Lock in a fixed order (by address) to avoid a deadlock, then hand the
    // step the two modules in their roles.
    let (first, second) = if Arc::as_ptr(&target.0) < Arc::as_ptr(&source.0) {
        (&target.0, &source.0)
    } else {
        (&source.0, &target.0)
    };
    let mut first = lock(first);
    let mut second = lock(second);
    // Re-identify which lock is the target by address.
    if Arc::as_ptr(&target.0) < Arc::as_ptr(&source.0) {
        step(&mut first, &second)
    } else {
        step(&mut second, &first)
    }
}

pub(super) fn register(dotnet: &mut ModuleBuilder<'_>) {
    dotnet
        .ty_existing::<DotnetModule>()
        // Import a type defined in or referenced by `source`, returning a
        // reference to it usable in this module.
        .named_method(
            "import_foreign_type",
            &["ty", "source"],
            |m: &DotnetModule,
             ty: OneOf<TypeArg>,
             source: DotnetModule|
             -> Result<DotnetTypeRef, String> {
                let ty = ty.0.into_type();
                with_two_modules(m, &source, |target, source| {
                    target
                        .import_foreign_type(&ty, source)
                        .map(DotnetTypeRef)
                        .map_err(error_text)
                })
            },
        )
        // Import a type signature of `source` (every type it names), returning
        // the equivalent signature in this module.
        .named_method(
            "import_foreign_signature",
            &["signature", "source"],
            |m: &DotnetModule,
             signature: DotnetTypeSig,
             source: DotnetModule|
             -> Result<DotnetTypeSig, String> {
                with_two_modules(m, &source, |target, source| {
                    target
                        .import_foreign_signature(&signature.0, source)
                        .map(DotnetTypeSig)
                        .map_err(error_text)
                })
            },
        )
        // Import a reference to a method defined in `source`.
        .named_method(
            "import_foreign_method",
            &["method", "source"],
            |m: &DotnetModule,
             method: DotnetMethodEntry,
             source: DotnetModule|
             -> Result<DotnetToken, String> {
                with_two_modules(m, &source, |target, source| {
                    target
                        .import_foreign_method(&method.0, source)
                        .map(DotnetToken)
                        .map_err(error_text)
                })
            },
        )
        // Import a reference to a field defined in `source`.
        .named_method(
            "import_foreign_field",
            &["field", "source"],
            |m: &DotnetModule,
             field: DotnetField,
             source: DotnetModule|
             -> Result<DotnetToken, String> {
                with_two_modules(m, &source, |target, source| {
                    target
                        .import_foreign_field(&field.0, source)
                        .map(DotnetToken)
                        .map_err(error_text)
                })
            },
        );
}
