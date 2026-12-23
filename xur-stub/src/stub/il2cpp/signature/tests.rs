//! A method's native signature by its metadata, and where each convention
//! puts its arguments. Nothing here needs a runtime: the descriptions are
//! written out as metadata would give them. The System V placements are
//! what the real hooks of `hook_tests` run through; the Windows x64 ones
//! are computed here and were never executed.

use hao_il2cpp_runtime::element;
use hooking::native::abi::{ArgPlan, CallPlan, Flavor, Loc, RetPlan};
use hooking::native::{CallConv, DataModel, Type};

use super::test_types::{
    self, TestType, by_reference, plain, struct_of, three_longs, value_type, vector3,
};
use super::{MethodDescription, NativeKind};

fn method(is_instance: bool, parameters: &[TestType], return_type: TestType) -> MethodDescription {
    let parameters: Vec<_> = parameters.iter().map(|ty| ("p", ty.clone())).collect();
    test_types::method("", is_instance, &parameters, return_type)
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
    for argument in &method.arguments {
        if argument.kind == NativeKind::Float {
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
                by_reference(),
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

#[test]
fn this_comes_first_and_the_method_info_last() {
    let instance = method(true, &[plain(element::R4)], plain(element::VOID));
    let signature = instance.native_signature(CallConv::SysV64).unwrap();
    assert_eq!(
        signature.args(),
        [Type::Pointer, Type::F32, Type::Pointer].as_slice()
    );

    let static_method = method(false, &[plain(element::R4)], plain(element::VOID));
    let signature = static_method.native_signature(CallConv::SysV64).unwrap();
    assert_eq!(signature.args(), [Type::F32, Type::Pointer].as_slice());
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
    let mixed = value_type(&[(0, Type::I64), (8, Type::F64)], 16);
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
    let pair = value_type(&[(0, Type::I32), (4, Type::I32)], 8);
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
