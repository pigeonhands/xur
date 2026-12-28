//! What the JIT is told of native methods, mostly their result types.
//!
//! A method registered in Rust declares its return type: in the signature
//! its Rust types give it, or, for a raw one, in the signature written beside
//! it. (A written one that is wrong costs an error, not a wrong result:
//! compiled code checks the kind of each value it is given.)
//! When that type is a scalar, `str` or `bytes`, every call returns exactly
//! that kind of value (a `u16` return becomes a `u16` integer), so the JIT
//! can keep the result in a native register instead of a boxed `Value`.

use facet::ScalarType;
use xur_bytecode::RtType;
use xur_resolve::{FloatKind, IntKind, PrimTy};
use xur_runtime::registry::Registry;
use xur_runtime::{BuiltinType, TypeDesc};
use xur_span::Symbol;

/// The type `receiver.method(..)` returns when `method` is a native method
/// of the receiver's type, or `None` when the method isn't native or its
/// return type isn't one every call is known to produce.
pub(crate) fn native_method_result(
    registry: &Registry,
    receiver: &RtType,
    method: Symbol,
) -> Option<RtType> {
    // Mirrors dispatch's lookup (`Interp::resolve_method`) for receivers
    // whose methods come from the registry.
    let function = match receiver {
        RtType::Native { id, .. } => registry.type_function_sym(*id, method)?,
        RtType::Prim(prim) => registry.builtin_method_sym(builtin_type(*prim)?, method)?,
        RtType::List(_) => registry.builtin_method_sym(BuiltinType::List, method)?,
        RtType::Tuple(_) => registry.builtin_method_sym(BuiltinType::Tuple, method)?,
        RtType::Ptr(_) => registry.builtin_method_sym(BuiltinType::Ptr, method)?,
        // A struct or enum's own methods are xur functions, typed from their
        // signature elsewhere; the rest have no registry methods to type.
        RtType::Adt { .. } | RtType::Any | RtType::Unit | RtType::Fn { .. } => return None,
    };
    let function = registry.function(function);
    let declared = match (&function.signature, &function.raw_sig) {
        (Some(signature), _) => &signature.ret_type,
        (None, Some(written)) => written.ret.as_ref()?,
        (None, None) => return None,
    };
    result_type(declared)
}

/// Whether a list's method `method` is registered as the one that adds an
/// item to its end. Registering another by that name changes that.
pub(crate) fn is_list_push(registry: &Registry, method: Symbol) -> bool {
    registry
        .builtin_method_sym(BuiltinType::List, method)
        .is_some_and(|id| {
            let signature = &registry.function(id).raw_sig;
            signature.as_ref().is_some_and(|sig| sig.appends_item)
        })
}

/// The builtin type whose methods a value of `prim` dispatches to.
fn builtin_type(prim: PrimTy) -> Option<BuiltinType> {
    Some(match prim {
        PrimTy::Bool => BuiltinType::Bool,
        PrimTy::Str => BuiltinType::Str,
        PrimTy::Bytes => BuiltinType::Bytes,
        PrimTy::Int(_) => BuiltinType::Int,
        PrimTy::Float(_) => BuiltinType::Float,
        PrimTy::Map => BuiltinType::Map,
        PrimTy::Record => BuiltinType::Record,
        // A type value's methods aren't builtin methods.
        PrimTy::Type => return None,
    })
}

/// The type of the value a native function declaring `ret` returns, when
/// that is fixed: a scalar converts to exactly its own width, and `str` and
/// `bytes` are always those. Generic, union and registered types aren't
/// typed here.
fn result_type(ret: &TypeDesc) -> Option<RtType> {
    let prim = match ret {
        TypeDesc::Shape(shape) => match ScalarType::try_from_shape(shape)? {
            ScalarType::Unit => return Some(RtType::Unit),
            ScalarType::Bool => PrimTy::Bool,
            ScalarType::Char | ScalarType::Str | ScalarType::String | ScalarType::CowStr => {
                PrimTy::Str
            }
            ScalarType::F32 => PrimTy::Float(FloatKind::F32),
            ScalarType::F64 => PrimTy::Float(FloatKind::F64),
            ScalarType::U8 => PrimTy::Int(IntKind::U8),
            ScalarType::U16 => PrimTy::Int(IntKind::U16),
            ScalarType::U32 => PrimTy::Int(IntKind::U32),
            ScalarType::U64 => PrimTy::Int(IntKind::U64),
            ScalarType::USize => PrimTy::Int(IntKind::Usize),
            ScalarType::I8 => PrimTy::Int(IntKind::I8),
            ScalarType::I16 => PrimTy::Int(IntKind::I16),
            ScalarType::I32 => PrimTy::Int(IntKind::I32),
            ScalarType::I64 => PrimTy::Int(IntKind::I64),
            ScalarType::ISize => PrimTy::Int(IntKind::Isize),
            // A 128-bit result is narrowed to 64 bits (or raises) when it is
            // converted, so its width isn't fixed.
            ScalarType::U128 | ScalarType::I128 => return None,
            // `ConstTypeId` and the address types (`SocketAddr`, `IpAddr`, …,
            // which exist only with facet's `net` feature) aren't values the
            // JIT keeps natively.
            _ => return None,
        },
        TypeDesc::Name("str") => PrimTy::Str,
        TypeDesc::Name("bytes") => PrimTy::Bytes,
        _ => return None,
    };
    Some(RtType::Prim(prim))
}
