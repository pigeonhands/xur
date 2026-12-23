//! Types and methods written out as metadata would describe them, for the
//! tests: none of them has a runtime to ask.

use hao_il2cpp_runtime::{NativeArgument, NativeKind, NativeReturn, element};
use hooking::native::{DataModel, Struct, Type};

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

/// A parameter passed by reference, whatever it refers to.
pub(in super::super) fn by_reference() -> TestType {
    (Type::Pointer, NativeKind::Address)
}

/// A value type with `fields` (offset and type each), `size` bytes long.
pub(in super::super) fn value_type(fields: &[(usize, Type)], size: usize) -> TestType {
    (Type::Struct(struct_of(fields, size)), NativeKind::Struct)
}

/// `UnityEngine.Vector3`: three floats.
pub(in super::super) fn vector3() -> TestType {
    value_type(&[(0, Type::F32), (4, Type::F32), (8, Type::F32)], 12)
}

/// A struct of three 64-bit integers.
pub(in super::super) fn three_longs() -> TestType {
    value_type(&[(0, Type::I64), (8, Type::I64), (16, Type::I64)], 24)
}

/// A method with `parameters` (name and type each), of managed `signature`.
pub(in super::super) fn method(
    signature: &str,
    is_instance: bool,
    parameters: &[(&str, TestType)],
    (returned, returned_kind): TestType,
) -> MethodDescription {
    let this = is_instance.then(|| ("this", plain(element::OBJECT)));
    MethodDescription {
        signature: signature.to_owned(),
        arguments: this
            .into_iter()
            .chain(parameters.iter().cloned())
            .map(|(name, (native_type, kind))| NativeArgument {
                name: name.to_owned(),
                native_type,
                kind,
            })
            .collect(),
        returned: NativeReturn {
            native_type: returned,
            kind: returned_kind,
        },
    }
}

/// A struct of `fields` (offset and type each) that is `size` bytes long.
///
/// A managed struct declared larger than its fields (an explicit size, or no
/// fields at all) is compiled to a union with a byte array of that size,
/// which the bytes added here stand for: one in each eight bytes, as that is
/// what the calling conventions classify by.
pub(in super::super) fn struct_of(fields: &[(usize, Type)], size: usize) -> Struct {
    let build = |padded: bool| {
        let mut builder = Struct::builder();
        for (offset, field_type) in fields {
            builder = builder.field_at(*offset, field_type.clone());
        }
        if padded {
            for offset in (0..size).step_by(8) {
                builder = builder.field_at(offset, Type::U8);
            }
            if !(size - 1).is_multiple_of(8) {
                builder = builder.field_at(size - 1, Type::U8);
            }
        }
        builder.build()
    };
    let plain = build(false);
    if size > 0 && plain.layout(DataModel::host()).size < size {
        build(true)
    } else {
        plain
    }
}
