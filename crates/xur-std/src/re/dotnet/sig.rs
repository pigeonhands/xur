use facet::Facet;
use hao::dotnet::signature::{ArrayShape, MethodSig, SigComparer, TypeSig};
use xur_runtime::OneOf;
use xur_runtime::registry::ModuleBuilder;

use super::args::TypeArg;
use super::types::DotnetTypeRef;
use super::{DotnetMethodSig, DotnetTypeSig};

/// Which shape a [`DotnetTypeSig`] is, from `TypeSigDef.kind`.
#[derive(Facet, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum TypeSigKind {
    /// A built-in type (`int`, `string`, `object`, ...).
    Primitive,
    /// A struct or enum.
    ValueType,
    /// A class, interface or delegate.
    Class,
    /// An unmanaged pointer, `T*`.
    Ptr,
    /// A managed reference, `ref T`.
    ByRef,
    /// A pinned local.
    Pinned,
    /// A one-dimensional, zero-based array, `T[]`.
    SzArray,
    /// A multi-dimensional array, `T[,]`.
    Array,
    /// A generic instance, `List<int>`.
    GenericInst,
    /// A type generic parameter, `!n`.
    Var,
    /// A method generic parameter, `!!n`.
    MVar,
    /// A function pointer.
    FnPtr,
    /// A type with a custom modifier (`modreq`/`modopt`).
    Modified,
}

fn kind_of(ty: &TypeSig) -> TypeSigKind {
    match ty {
        TypeSig::Primitive(_) => TypeSigKind::Primitive,
        TypeSig::ValueType(_) => TypeSigKind::ValueType,
        TypeSig::Class(_) => TypeSigKind::Class,
        TypeSig::Ptr(_) => TypeSigKind::Ptr,
        TypeSig::ByRef(_) => TypeSigKind::ByRef,
        TypeSig::Pinned(_) => TypeSigKind::Pinned,
        TypeSig::SzArray(_) => TypeSigKind::SzArray,
        TypeSig::Array { .. } => TypeSigKind::Array,
        TypeSig::GenericInst { .. } => TypeSigKind::GenericInst,
        TypeSig::Var(_) => TypeSigKind::Var,
        TypeSig::MVar(_) => TypeSigKind::MVar,
        TypeSig::FnPtr(_) => TypeSigKind::FnPtr,
        TypeSig::Modified { .. } => TypeSigKind::Modified,
    }
}

/// The type a `ptr`, `by_ref`, `pinned`, array or `modreq`/`modopt` wraps.
fn element_of(ty: &TypeSig) -> Option<TypeSig> {
    match ty {
        TypeSig::Ptr(inner)
        | TypeSig::ByRef(inner)
        | TypeSig::Pinned(inner)
        | TypeSig::SzArray(inner)
        | TypeSig::Modified { ty: inner, .. } => Some((**inner).clone()),
        TypeSig::Array { element, .. } => Some((**element).clone()),
        TypeSig::GenericInst { generic, .. } => Some((**generic).clone()),
        TypeSig::Primitive(_)
        | TypeSig::ValueType(_)
        | TypeSig::Class(_)
        | TypeSig::Var(_)
        | TypeSig::MVar(_)
        | TypeSig::FnPtr(_) => None,
    }
}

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

    // A class, interface or delegate type (`class` in ILAsm).
    sig.named_function("class", &["ty"], |ty: OneOf<TypeArg>| {
        DotnetTypeSig(TypeSig::class(ty.0.into_type()))
    });
    // A struct or enum type (`valuetype` in ILAsm).
    sig.named_function("value_type", &["ty"], |ty: OneOf<TypeArg>| {
        DotnetTypeSig(TypeSig::value_type(ty.0.into_type()))
    });
    // A generic class instance, `generic_type<type_args..>`, where
    // `generic_type` is the open generic class (e.g. ``List`1``).
    sig.named_function(
        "generic_inst",
        &["generic_type", "type_args"],
        |generic_type: OneOf<TypeArg>, type_args: Vec<DotnetTypeSig>| {
            let args = type_args.into_iter().map(|arg| arg.0).collect();
            DotnetTypeSig(TypeSig::generic_class(generic_type.0.into_type(), args))
        },
    );
    // A generic struct instance, as `generic_inst` for a value type.
    sig.named_function(
        "generic_value_type_inst",
        &["generic_type", "type_args"],
        |generic_type: OneOf<TypeArg>, type_args: Vec<DotnetTypeSig>| {
            let args = type_args.into_iter().map(|arg| arg.0).collect();
            DotnetTypeSig(TypeSig::generic_value_type(
                generic_type.0.into_type(),
                args,
            ))
        },
    );
    // A multi-dimensional array, `elem[,]`: `rank` dimensions, with optional
    // `sizes` and lower `bounds` (empty for the defaults).
    sig.named_function(
        "array",
        &["elem", "rank", "sizes", "bounds"],
        |elem: DotnetTypeSig, rank: u32, sizes: Vec<u32>, bounds: Vec<i32>| {
            DotnetTypeSig(TypeSig::array(
                elem.0,
                ArrayShape {
                    rank,
                    sizes,
                    lo_bounds: bounds,
                },
            ))
        },
    );
    // A type generic parameter, `!number` (the enclosing type's).
    sig.named_function("var", &["number"], |number: u32| {
        DotnetTypeSig(TypeSig::Var(number))
    });
    // A method generic parameter, `!!number` (the enclosing method's).
    sig.named_function("mvar", &["number"], |number: u32| {
        DotnetTypeSig(TypeSig::MVar(number))
    });
    // A function pointer, `delegate*<...>`, with its signature.
    sig.named_function("fn_ptr", &["signature"], |signature: DotnetMethodSig| {
        DotnetTypeSig(TypeSig::FnPtr(Box::new(signature.0)))
    });
    // A required custom modifier, `modreq(modifier) elem` (callers must
    // understand it): C# emits these for `in` parameters and `init` setters.
    sig.named_function(
        "modreq",
        &["modifier", "elem"],
        |modifier: OneOf<TypeArg>, elem: DotnetTypeSig| {
            DotnetTypeSig(TypeSig::Modified {
                required: true,
                modifier: modifier.0.into_type(),
                ty: Box::new(elem.0),
            })
        },
    );
    // An optional custom modifier, `modopt(modifier) elem`.
    sig.named_function(
        "modopt",
        &["modifier", "elem"],
        |modifier: OneOf<TypeArg>, elem: DotnetTypeSig| {
            DotnetTypeSig(TypeSig::Modified {
                required: false,
                modifier: modifier.0.into_type(),
                ty: Box::new(elem.0),
            })
        },
    );
    // Whether two type signatures describe the same type, as hao's signature
    // comparer decides it (also what `==` does).
    sig.named_function("eq", &["a", "b"], |a: DotnetTypeSig, b: DotnetTypeSig| {
        SigComparer::new().eq_type(&a.0, &b.0)
    });
}

/// The readers of `TypeSigDef` and `MethodSigDef`; runs after `mod.rs`
/// registers the two types.
pub(super) fn register_signature_methods(dotnet: &mut ModuleBuilder<'_>) {
    dotnet.ty::<TypeSigKind>();
    dotnet
        .ty_existing::<DotnetTypeSig>()
        .method("is_void", |ty: &DotnetTypeSig| ty.0.is_void())
        // Which shape the signature is.
        .method("kind", |ty: &DotnetTypeSig| -> TypeSigKind {
            kind_of(&ty.0)
        })
        // The type a `ptr`, `by_ref`, `pinned`, array or modifier wraps, or a
        // generic instance's open type; `none` for a leaf type.
        .method(
            "element_type",
            |ty: &DotnetTypeSig| -> Option<DotnetTypeSig> { element_of(&ty.0).map(DotnetTypeSig) },
        )
        // A generic instance's type arguments (`int` of `List<int>`), else
        // empty.
        .method(
            "generic_arguments",
            |ty: &DotnetTypeSig| -> Vec<DotnetTypeSig> {
                match &ty.0 {
                    TypeSig::GenericInst { args, .. } => {
                        args.iter().cloned().map(DotnetTypeSig).collect()
                    }
                    _ => Vec::new(),
                }
            },
        )
        // The type this signature names, for a class, value type, generic
        // instance or custom modifier; `none` otherwise.
        .method("type_ref", |ty: &DotnetTypeSig| -> Option<DotnetTypeRef> {
            ty.0.type_def_or_ref().cloned().map(DotnetTypeRef)
        })
        // A generic parameter's number, for a `var` (`!n`) or `mvar` (`!!n`).
        .method("param_number", |ty: &DotnetTypeSig| -> Option<i64> {
            match &ty.0 {
                TypeSig::Var(number) | TypeSig::MVar(number) => Some(i64::from(*number)),
                _ => None,
            }
        });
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
