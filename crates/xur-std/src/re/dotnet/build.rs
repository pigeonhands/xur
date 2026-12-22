//! Constructors for the types and methods of a module being built.

use hao::prelude::*;
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{Raise, RuntimeError};

use super::args::AnyWellKnownMethod;
use super::body;
use super::types::*;
use crate::error_text;
use xur_runtime::lock;

pub(super) fn register(dotnet: &mut ModuleBuilder<'_>) {
    // --- type/method construction ---

    dotnet.named_function(
        "static_class",
        &["module", "namespace", "name"],
        |module: DotnetModule, namespace: String, name: String| -> Raise<DotnetTypeDef> {
            let base = match lock(&module.0).corlib_type("System.Object") {
                Ok(base) => base,
                Err(e) => return Raise(Err(RuntimeError::new(error_text(e)))),
            };
            let td = TypeDef::new_static_class(&namespace, &name, base);
            Raise(Ok(DotnetTypeDef(Entry::new(td))))
        },
    );

    dotnet.named_function(
        "public_static_method",
        &["name", "sig", "body"],
        |name: String, sig: DotnetMethodSig, body: DotnetMethodBody| -> DotnetMethodEntry {
            let method = Method::public_static(&name, sig.0).with_body(body.0);
            DotnetMethodEntry(Entry::new(method))
        },
    );

    dotnet.named_function(
        "pinvoke_method",
        &["name", "sig", "scope", "import_name"],
        |name: String,
         sig: DotnetMethodSig,
         scope: DotnetModuleRef,
         import_name: String|
         -> DotnetMethodEntry {
            // A `static extern` P/Invoke import: no body, resolved at runtime
            // against `scope` (a module ref from `module.add_module_ref`). A VM
            // run resolves it through an `options().pinvoke` hook instead.
            let method = Method::new_pinvoke(
                &name,
                sig.0,
                scope.0,
                &import_name,
                PInvokeMapFlags::empty(),
            );
            DotnetMethodEntry(Entry::new(method))
        },
    );

    dotnet.named_function(
        "class",
        &["module", "namespace", "name"],
        |module: DotnetModule, namespace: String, name: String| -> Raise<DotnetTypeDef> {
            let base = match lock(&module.0).corlib_type("System.Object") {
                Ok(base) => base,
                Err(e) => return Raise(Err(RuntimeError::new(error_text(e)))),
            };
            let td = TypeDef::new(TypeAttributes::Public, &namespace, &name, Some(base));
            Raise(Ok(DotnetTypeDef(Entry::new(td))))
        },
    );

    dotnet.named_function(
        "public_method",
        &["name", "sig", "body"],
        |name: String, sig: DotnetMethodSig, body: DotnetMethodBody| -> DotnetMethodEntry {
            // Instance (no `static` flag); pair with `sig::method_instance` so the
            // receiver is argument 0.
            let method = Method::new(MethodFlags::Public | MethodFlags::HideBySig, &name, sig.0)
                .with_body(body.0);
            DotnetMethodEntry(Entry::new(method))
        },
    );

    dotnet.named_function(
        "static_constructor",
        &["body"],
        |body: DotnetMethodBody| -> DotnetMethodEntry {
            // `static void .cctor()`: the type initializer, run before the
            // type's statics are first used.
            let method = Method::new(
                MethodFlags::Private
                    | MethodFlags::Static
                    | MethodFlags::HideBySig
                    | MethodFlags::SpecialName
                    | MethodFlags::RTSpecialName,
                ".cctor",
                MethodSig::new_static(TypeSig::VOID, Vec::new()),
            )
            .with_body(body.0);
            DotnetMethodEntry(Entry::new(method))
        },
    );

    dotnet.named_function(
        "constructor",
        &["params", "body"],
        |params: Vec<DotnetTypeSig>, body: DotnetMethodBody| -> DotnetMethodEntry {
            // `public instance void .ctor(<params>)`: only the parameter types are
            // given (return is always void, receiver implicit). Pair with
            // `sig::method_instance` and open the body with a base-constructor call.
            let params = params.into_iter().map(|t| t.0).collect();
            let method = Method::new_ctor(params).with_body(body.0);
            DotnetMethodEntry(Entry::new(method))
        },
    );

    dotnet.named_function(
        "well_known_call_kind",
        &["method"],
        |method: AnyWellKnownMethod| -> String {
            body::call_kind_name(method.0.default_call_kind()).to_string()
        },
    );
}
