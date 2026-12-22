use hao::dotnet::signature::{MethodSig, TypeSig};
use xur_runtime::registry::ModuleBuilder;

use super::{DotnetMethodSig, DotnetTypeSig};

pub(super) fn register(dotnet: &mut ModuleBuilder<'_>) {
    let mut sig = dotnet.submodule("sig");

    sig.function("void", || DotnetTypeSig(TypeSig::VOID));
    sig.function("bool", || DotnetTypeSig(TypeSig::BOOL));
    sig.function("char", || DotnetTypeSig(TypeSig::CHAR));
    sig.function("int32", || DotnetTypeSig(TypeSig::INT32));
    sig.function("int64", || DotnetTypeSig(TypeSig::INT64));
    sig.function("float64", || DotnetTypeSig(TypeSig::FLOAT64));
    sig.function("string", || DotnetTypeSig(TypeSig::STRING));
    sig.function("object", || DotnetTypeSig(TypeSig::OBJECT));
    sig.function("intptr", || DotnetTypeSig(TypeSig::NATIVE_INT));
    sig.function("int8", || DotnetTypeSig(TypeSig::SBYTE));
    sig.function("uint8", || DotnetTypeSig(TypeSig::BYTE));
    sig.function("int16", || DotnetTypeSig(TypeSig::INT16));
    sig.function("uint16", || DotnetTypeSig(TypeSig::UINT16));
    sig.function("uint32", || DotnetTypeSig(TypeSig::UINT32));
    sig.function("uint64", || DotnetTypeSig(TypeSig::UINT64));
    sig.function("float32", || DotnetTypeSig(TypeSig::FLOAT32));
    sig.function("uintptr", || DotnetTypeSig(TypeSig::NATIVE_UINT));
    sig.named_function("sz_array", &["elem"], |elem: DotnetTypeSig| {
        DotnetTypeSig(TypeSig::sz_array(elem.0))
    });
    // A managed reference, `ref elem` (also `in` / `out`).
    sig.named_function("by_ref", &["elem"], |elem: DotnetTypeSig| {
        DotnetTypeSig(TypeSig::by_ref(elem.0))
    });
    // An unmanaged pointer, `elem*`.
    sig.named_function("ptr", &["elem"], |elem: DotnetTypeSig| {
        DotnetTypeSig(TypeSig::ptr(elem.0))
    });
    sig.function("typed_reference", || {
        DotnetTypeSig(TypeSig::TYPED_REFERENCE)
    });
    // A pinned local, `elem` the GC won't move (only valid as a local's type).
    sig.named_function("pinned", &["elem"], |elem: DotnetTypeSig| {
        DotnetTypeSig(TypeSig::pinned(elem.0))
    });

    sig.named_function(
        "method_static",
        &["ret", "params"],
        |ret: DotnetTypeSig, params: Vec<DotnetTypeSig>| -> DotnetMethodSig {
            let param_sigs = params.into_iter().map(|p| p.0).collect();
            DotnetMethodSig(MethodSig::new_static(ret.0, param_sigs))
        },
    );

    sig.named_function(
        "method_instance",
        &["ret", "params"],
        |ret: DotnetTypeSig, params: Vec<DotnetTypeSig>| -> DotnetMethodSig {
            let param_sigs = params.into_iter().map(|p| p.0).collect();
            DotnetMethodSig(MethodSig::new_instance(ret.0, param_sigs))
        },
    );

    // The signature of a native function with the C calling convention, for
    // an emitter's `calli`.
    sig.named_function(
        "method_native",
        &["ret", "params"],
        |ret: DotnetTypeSig, params: Vec<DotnetTypeSig>| -> DotnetMethodSig {
            let param_sigs = params.into_iter().map(|p| p.0).collect();
            DotnetMethodSig(MethodSig::native(ret.0, param_sigs))
        },
    );
}

/// The readers of `TypeSigDef` and `MethodSigDef`; runs after `mod.rs`
/// registers the two types.
pub(super) fn register_signature_methods(dotnet: &mut ModuleBuilder<'_>) {
    dotnet
        .ty_existing::<DotnetTypeSig>()
        .method("is_void", |ty: &DotnetTypeSig| ty.0.is_void());
    dotnet
        .ty_existing::<DotnetMethodSig>()
        // The return type.
        .method("ret", |signature: &DotnetMethodSig| -> DotnetTypeSig {
            DotnetTypeSig(signature.0.ret.clone())
        })
        // The parameter types, without `this`.
        .method(
            "params",
            |signature: &DotnetMethodSig| -> Vec<DotnetTypeSig> {
                signature
                    .0
                    .params
                    .iter()
                    .cloned()
                    .map(DotnetTypeSig)
                    .collect()
            },
        )
        // Whether the method takes a `this` argument (an instance method).
        .method("has_this", |signature: &DotnetMethodSig| {
            signature.0.has_this()
        });
}
