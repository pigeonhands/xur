//! A method's native signature by its metadata, and where each convention
//! puts its arguments. Nothing here needs a runtime: the descriptions are
//! written out as metadata would give them. The System V placements are
//! what the real hooks of `hook_tests` run through; the Windows x64 ones
//! are computed here and were never executed.

use hao_il2cpp_runtime::element;
use hooking::native::abi::{ArgPlan, CallPlan, Flavor, Loc, RetPlan};
use hooking::native::{CallConv, DataModel, Type};

use super::{Kind, ManagedType, MethodDescription, struct_of};

/// The type of a plain (not by-reference, not value type) `element`.
fn plain(element: i32) -> ManagedType {
    ManagedType::of_element(element, false, None).unwrap()
}

/// A value type whose values are laid out as `layout`.
fn value_type(layout: Type) -> ManagedType {
    ManagedType::of_element(element::VALUETYPE, false, Some(layout)).unwrap()
}

/// `UnityEngine.Vector3`: three floats.
fn vector3() -> ManagedType {
    value_type(Type::Struct(struct_of(
        &[(0, Type::F32), (4, Type::F32), (8, Type::F32)],
        12,
    )))
}

/// A struct of three 64-bit integers.
fn three_longs() -> ManagedType {
    value_type(Type::Struct(struct_of(
        &[(0, Type::I64), (8, Type::I64), (16, Type::I64)],
        24,
    )))
}

fn method(
    is_instance: bool,
    parameters: &[ManagedType],
    return_type: ManagedType,
) -> MethodDescription {
    MethodDescription {
        signature: String::new(),
        is_instance,
        parameters: parameters
            .iter()
            .enumerate()
            .map(|(index, ty)| (format!("p{index}"), ty.clone()))
            .collect(),
        return_type,
    }
}

/// Where one argument is.
#[derive(Debug, PartialEq, Eq)]
enum Placed {
    /// Its pieces, each in a register or a stack slot.
    In(Vec<Loc>),
    /// A copy in memory, whose address is here.
    ByReference(Loc),
}

fn one(loc: Loc) -> Placed {
    Placed::In(vec![loc])
}

fn placements(plan: &CallPlan) -> Vec<Placed> {
    plan.args
        .iter()
        .map(|argument| match argument {
            ArgPlan::Value(pieces) => Placed::In(pieces.iter().map(|piece| piece.loc).collect()),
            ArgPlan::ByRef { loc, .. } => Placed::ByReference(*loc),
            other => panic!("{other:?}"),
        })
        .collect()
}

fn system_v(method: &MethodDescription) -> CallPlan {
    CallPlan::new(
        &method.native_signature(CallConv::SysV64).unwrap(),
        Flavor::Unix,
    )
}

fn windows_x64(method: &MethodDescription) -> CallPlan {
    CallPlan::new(
        &method.native_signature(CallConv::Win64).unwrap(),
        Flavor::Msvc,
    )
}

#[test]
fn each_element_type_is_its_c_type() {
    let cases = [
        (element::VOID, Type::Void, Kind::Nothing),
        (element::BOOLEAN, Type::U8, Kind::Bool),
        (element::CHAR, Type::U16, Kind::Integer),
        (element::I1, Type::I8, Kind::Integer),
        (element::U1, Type::U8, Kind::Integer),
        (element::I2, Type::I16, Kind::Integer),
        (element::U2, Type::U16, Kind::Integer),
        (element::I4, Type::I32, Kind::Integer),
        (element::U4, Type::U32, Kind::Integer),
        (element::I8, Type::I64, Kind::Integer),
        (element::U8, Type::U64, Kind::Integer),
        (element::I, Type::isize(), Kind::Integer),
        (element::U, Type::usize(), Kind::Integer),
        (element::R4, Type::F32, Kind::Float),
        (element::R8, Type::F64, Kind::Float),
        (element::PTR, Type::Pointer, Kind::Address),
        (element::FNPTR, Type::Pointer, Kind::Address),
        (element::VAR, Type::Pointer, Kind::Address),
        (element::MVAR, Type::Pointer, Kind::Address),
        (element::STRING, Type::Pointer, Kind::Object),
        (element::CLASS, Type::Pointer, Kind::Object),
        (element::OBJECT, Type::Pointer, Kind::Object),
        (element::SZARRAY, Type::Pointer, Kind::Object),
        (element::ARRAY, Type::Pointer, Kind::Object),
        // A generic instance of a class.
        (element::GENERICINST, Type::Pointer, Kind::Object),
    ];
    for (element, native, kind) in cases {
        assert_eq!(
            plain(element),
            ManagedType { native, kind },
            "element {element:#x}"
        );
    }
}

#[test]
fn a_by_reference_parameter_is_an_address_whatever_it_refers_to() {
    for element in [
        element::I4,
        element::R8,
        element::STRING,
        element::VALUETYPE,
    ] {
        assert_eq!(
            ManagedType::of_element(element, true, None).unwrap(),
            ManagedType {
                native: Type::Pointer,
                kind: Kind::Address
            }
        );
    }
}

#[test]
fn a_value_type_is_its_underlying_integer_or_a_struct_of_its_fields() {
    // An enum.
    assert_eq!(
        value_type(Type::I32),
        ManagedType {
            native: Type::I32,
            kind: Kind::Integer
        }
    );
    assert_eq!(vector3().kind, Kind::Struct);
    assert_eq!(vector3().native.layout(DataModel::host()).size, 12);
    // A generic instance of a struct, such as `Nullable<int>`.
    let nullable = Type::Struct(struct_of(&[(0, Type::U8), (4, Type::I32)], 8));
    assert_eq!(
        ManagedType::of_element(element::GENERICINST, false, Some(nullable.clone())).unwrap(),
        ManagedType {
            native: nullable,
            kind: Kind::Struct
        }
    );
    // A value type whose fields could not be read has no C type.
    assert!(ManagedType::of_element(element::VALUETYPE, false, None).is_err());
    // Nor has `TypedReference`.
    assert!(ManagedType::of_element(0x16, false, None).is_err());
}

#[test]
fn a_struct_declared_larger_than_its_fields_is_as_large_as_declared() {
    let size =
        |fields: &[(usize, Type)], size| struct_of(fields, size).layout(DataModel::host()).size;
    // Fields that fill the struct: nothing is added.
    assert_eq!(
        struct_of(&[(0, Type::I32), (4, Type::I32)], 8)
            .fields()
            .len(),
        2
    );
    assert_eq!(size(&[(0, Type::I32), (4, Type::I32)], 8), 8);
    // No fields at all: one byte.
    assert_eq!(size(&[], 1), 1);
    // An explicit size past the fields.
    assert_eq!(size(&[(0, Type::I32)], 16), 16);
    assert_eq!(size(&[(0, Type::U8)], 24), 24);
    assert_eq!(size(&[(0, Type::U8)], 13), 13);
}

/// The register each argument and the return used to be read from: every
/// parameter in the next register of its kind, `float` and `double` in the
/// float ones, the rest in the integer ones.
fn next_register_of_each_kind(method: &MethodDescription) -> Vec<Placed> {
    let (mut integers, mut floats) = (0u8, 0u8);
    let mut placed = Vec::new();
    for (_, ty) in method.arguments() {
        if ty.kind == Kind::Float {
            placed.push(one(Loc::Sse(floats)));
            floats += 1;
        } else {
            placed.push(one(Loc::Gpr(integers)));
            integers += 1;
        }
    }
    // The `MethodInfo*`.
    placed.push(one(Loc::Gpr(integers)));
    placed
}

#[test]
fn register_arguments_are_where_the_next_register_of_each_kind_is() {
    let object = plain(element::OBJECT);
    let methods = [
        // The shapes of `hook_tests`' hooked functions.
        method(
            false,
            &[plain(element::I4), plain(element::R4), plain(element::I8)],
            plain(element::I8),
        ),
        method(
            true,
            &[plain(element::R8), plain(element::I4)],
            plain(element::VOID),
        ),
        method(true, &[plain(element::I4)], plain(element::I4)),
        method(true, &[], plain(element::R4)),
        method(true, &[], plain(element::R8)),
        method(true, &[], plain(element::BOOLEAN)),
        method(true, &[], object.clone()),
        method(true, &[plain(element::I8)], plain(element::I8)),
        // Every kind of register argument together.
        method(
            true,
            &[
                plain(element::BOOLEAN),
                plain(element::R4),
                plain(element::STRING),
                plain(element::R8),
                plain(element::CHAR),
                ManagedType::of_element(element::I4, true, None).unwrap(),
            ],
            object,
        ),
    ];
    for method in &methods {
        let plan = system_v(method);
        assert_eq!(placements(&plan), next_register_of_each_kind(method));
        assert_eq!(plan.stack_size, 0);
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn the_return_register_is_the_one_the_table_of_return_types_gives() {
    use super::super::hook::return_class;
    use hooking::ReturnClass;
    for element in [
        element::VOID,
        element::BOOLEAN,
        element::CHAR,
        element::I1,
        element::U2,
        element::I4,
        element::U8,
        element::I,
        element::R4,
        element::R8,
        element::PTR,
        element::STRING,
        element::CLASS,
        element::OBJECT,
        element::GENERICINST,
        element::SZARRAY,
        element::ARRAY,
    ] {
        let plan = system_v(&method(false, &[], plain(element)));
        let by_table = return_class(element);
        match &plan.ret {
            RetPlan::Void => assert_eq!(by_table, ReturnClass::Void),
            RetPlan::Regs(pieces) => match pieces.as_slice() {
                [piece] if piece.loc == Loc::Gpr(0) => {
                    assert!(matches!(by_table, ReturnClass::Int | ReturnClass::Ptr))
                }
                [piece] if piece.loc == Loc::Sse(0) && piece.size == 4 => {
                    assert_eq!(by_table, ReturnClass::F32)
                }
                [piece] if piece.loc == Loc::Sse(0) => assert_eq!(by_table, ReturnClass::F64),
                other => panic!("element {element:#x}: {other:?}"),
            },
            other => panic!("element {element:#x}: {other:?}"),
        }
    }
}

#[test]
fn this_comes_first_and_the_method_info_last() {
    let instance = method(true, &[plain(element::R4)], plain(element::VOID));
    let signature = instance.native_signature(CallConv::SysV64).unwrap();
    assert_eq!(
        signature.args(),
        [Type::Pointer, Type::F32, Type::Pointer].as_slice()
    );
    let arguments = instance.arguments();
    assert_eq!(arguments[0].0, "this");
    assert_eq!(arguments[0].1.kind, Kind::Object);
    assert_eq!(arguments.len(), 2);

    let static_method = method(false, &[plain(element::R4)], plain(element::VOID));
    let signature = static_method.native_signature(CallConv::SysV64).unwrap();
    assert_eq!(signature.args(), [Type::F32, Type::Pointer].as_slice());
    assert_eq!(static_method.arguments().len(), 1);
}

#[test]
fn a_struct_of_floats_by_value_is_in_float_registers_or_by_reference() {
    // void Teleport(this, float delay, Vector3 position, int source)
    let teleport = method(
        true,
        &[plain(element::R4), vector3(), plain(element::I4)],
        plain(element::VOID),
    );
    // System V: x and y share one register, z takes the next.
    assert_eq!(
        placements(&system_v(&teleport)),
        [
            one(Loc::Gpr(0)),
            one(Loc::Sse(0)),
            Placed::In(vec![Loc::Sse(1), Loc::Sse(2)]),
            one(Loc::Gpr(1)),
            one(Loc::Gpr(2)),
        ]
    );
    // Windows x64: twelve bytes fit no register, so the caller passes the
    // address of a copy; every argument takes the register of its position.
    assert_eq!(
        placements(&windows_x64(&teleport)),
        [
            one(Loc::Gpr(0)),
            one(Loc::Sse(1)),
            Placed::ByReference(Loc::Gpr(2)),
            one(Loc::Gpr(3)),
            one(Loc::Stack(0)),
        ]
    );
}

#[test]
fn a_struct_of_an_integer_and_a_float_is_split_between_the_kinds() {
    let mixed = value_type(Type::Struct(struct_of(
        &[(0, Type::I64), (8, Type::F64)],
        16,
    )));
    let take = method(false, &[plain(element::I4), mixed], plain(element::VOID));
    assert_eq!(
        placements(&system_v(&take)),
        [
            one(Loc::Gpr(0)),
            Placed::In(vec![Loc::Gpr(1), Loc::Sse(0)]),
            one(Loc::Gpr(2)),
        ]
    );
    assert_eq!(
        placements(&windows_x64(&take)),
        [
            one(Loc::Gpr(0)),
            Placed::ByReference(Loc::Gpr(1)),
            one(Loc::Gpr(2)),
        ]
    );
}

#[test]
fn a_small_struct_is_one_integer_register_on_both() {
    // Eight bytes: one register on System V and on Windows x64 alike.
    let pair = value_type(Type::Struct(struct_of(
        &[(0, Type::I32), (4, Type::I32)],
        8,
    )));
    let take = method(false, &[pair], plain(element::VOID));
    assert_eq!(
        placements(&system_v(&take)),
        [one(Loc::Gpr(0)), one(Loc::Gpr(1))]
    );
    assert_eq!(
        placements(&windows_x64(&take)),
        [one(Loc::Gpr(0)), one(Loc::Gpr(1))]
    );
}

#[test]
fn a_struct_too_large_for_registers_is_on_the_stack_or_by_reference() {
    let take = method(
        true,
        &[three_longs(), plain(element::I4)],
        plain(element::VOID),
    );
    let plan = system_v(&take);
    assert_eq!(
        placements(&plan),
        [
            one(Loc::Gpr(0)),
            Placed::In(vec![Loc::Stack(0), Loc::Stack(8), Loc::Stack(16)]),
            one(Loc::Gpr(1)),
            one(Loc::Gpr(2)),
        ]
    );
    assert_eq!(plan.stack_size, 24);
    assert_eq!(
        placements(&windows_x64(&take)),
        [
            one(Loc::Gpr(0)),
            Placed::ByReference(Loc::Gpr(1)),
            one(Loc::Gpr(2)),
            one(Loc::Gpr(3)),
        ]
    );
}

#[test]
fn a_large_struct_is_returned_through_a_hidden_first_pointer() {
    let bounds = method(true, &[plain(element::I4)], three_longs());
    let plan = system_v(&bounds);
    assert_eq!(plan.ret, RetPlan::Indirect { loc: Loc::Gpr(0) });
    // Every argument moves one integer register along.
    assert_eq!(
        placements(&plan),
        [one(Loc::Gpr(1)), one(Loc::Gpr(2)), one(Loc::Gpr(3))]
    );
    let plan = windows_x64(&bounds);
    assert_eq!(plan.ret, RetPlan::Indirect { loc: Loc::Gpr(0) });
    assert_eq!(
        placements(&plan),
        [one(Loc::Gpr(1)), one(Loc::Gpr(2)), one(Loc::Gpr(3))]
    );
    // Twelve bytes of floats come back in two float registers on System V,
    // and through the pointer on Windows x64.
    let position = method(true, &[], vector3());
    assert!(matches!(
        &system_v(&position).ret,
        RetPlan::Regs(pieces) if pieces.iter().map(|p| p.loc).collect::<Vec<_>>() == [Loc::Sse(0), Loc::Sse(1)]
    ));
    assert_eq!(
        windows_x64(&position).ret,
        RetPlan::Indirect { loc: Loc::Gpr(0) }
    );
}

#[test]
fn arguments_past_the_registers_are_on_the_stack() {
    // this + six integers + the MethodInfo*: eight integer arguments.
    let many = method(true, &vec![plain(element::I4); 6], plain(element::I4));
    assert_eq!(
        placements(&system_v(&many)),
        [
            one(Loc::Gpr(0)),
            one(Loc::Gpr(1)),
            one(Loc::Gpr(2)),
            one(Loc::Gpr(3)),
            one(Loc::Gpr(4)),
            one(Loc::Gpr(5)),
            one(Loc::Stack(0)),
            one(Loc::Stack(8)),
        ]
    );
    assert_eq!(
        placements(&windows_x64(&many)),
        [
            one(Loc::Gpr(0)),
            one(Loc::Gpr(1)),
            one(Loc::Gpr(2)),
            one(Loc::Gpr(3)),
            one(Loc::Stack(0)),
            one(Loc::Stack(8)),
            one(Loc::Stack(16)),
            one(Loc::Stack(24)),
        ]
    );
}
