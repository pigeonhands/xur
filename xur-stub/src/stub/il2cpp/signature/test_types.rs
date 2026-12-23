//! Types and methods written out as metadata would describe them, for the
//! tests: none of them has a runtime to ask.

use hao_il2cpp_runtime::{NativeArgument, NativeKind, NativeReturn, element};
use hooking::native::{Signature, Struct, Type};

use super::MethodDescription;

/// A type as compiled code passes its values, and what they are.
pub(in super::super) type TestType = (Type, NativeKind);

/// The type of a plain (not by-reference, not value type) `element`.
pub(in super::super) fn plain(element: i32) -> TestType {
    match element {
        element::VOID => (Type::Void, NativeKind::Nothing),
        element::BOOLEAN => (Type::U8, NativeKind::Boolean),
        element::CHAR | element::U2 => (Type::U16, NativeKind::Integer),
        element::I1 => (Type::I8, NativeKind::Integer),
        element::U1 => (Type::U8, NativeKind::Integer),
        element::I2 => (Type::I16, NativeKind::Integer),
        element::I4 => (Type::I32, NativeKind::Integer),
        element::U4 => (Type::U32, NativeKind::Integer),
        element::I8 => (Type::I64, NativeKind::Integer),
        element::U8 => (Type::U64, NativeKind::Integer),
        element::I => (Type::isize(), NativeKind::Integer),
        element::U => (Type::usize(), NativeKind::Integer),
        element::R4 => (Type::F32, NativeKind::Float),
        element::R8 => (Type::F64, NativeKind::Float),
        element::PTR | element::FNPTR => (Type::Pointer, NativeKind::Address),
        element::STRING
        | element::CLASS
        | element::OBJECT
        | element::GENERICINST
        | element::SZARRAY
        | element::ARRAY => (Type::Pointer, NativeKind::Object),
        other => panic!("element type {other:#x} is not a plain one"),
    }
}

/// A value type with `fields`, one after another.
fn value_type(fields: [Type; 3]) -> TestType {
    let layout = fields
        .into_iter()
        .fold(Struct::builder(), |layout, field| layout.field(field));
    (Type::Struct(layout.build()), NativeKind::Struct)
}

/// `UnityEngine.Vector3`: three floats.
pub(in super::super) fn vector3() -> TestType {
    value_type([Type::F32, Type::F32, Type::F32])
}

/// A struct of three 64-bit integers.
pub(in super::super) fn three_longs() -> TestType {
    value_type([Type::I64, Type::I64, Type::I64])
}

/// A method with `parameters` (name and type each), of managed `signature`.
pub(in super::super) fn method(
    signature: &str,
    is_instance: bool,
    parameters: &[(&str, TestType)],
    (returned, returned_kind): TestType,
) -> MethodDescription {
    let this = is_instance.then(|| ("this", plain(element::OBJECT)));
    let arguments: Vec<_> = this
        .into_iter()
        .chain(parameters.iter().cloned())
        .map(|(name, (native_type, kind))| NativeArgument {
            name: name.to_owned(),
            native_type,
            kind,
        })
        .collect();
    let native_signature = Signature::builder()
        .args(
            arguments
                .iter()
                .map(|argument| argument.native_type.clone()),
        )
        // The `MethodInfo*`.
        .arg(Type::Pointer)
        .ret(returned.clone())
        .build()
        .unwrap();
    MethodDescription {
        signature: signature.to_owned(),
        arguments,
        native_signature,
        returned: NativeReturn {
            native_type: returned,
            kind: returned_kind,
        },
    }
}
