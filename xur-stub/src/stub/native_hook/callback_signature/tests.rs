//! The signature a callback's types describe, and where each convention
//! puts its arguments. The System V placements are also what real hooks in
//! `callback_tests` run through; the Windows x64 ones are computed here and
//! were never executed.

use hooking::native::abi::{ArgPlan, CallPlan, Flavor, Loc, RetPlan};
use hooking::native::{CallConv, Signature, Type};
use xur_runtime::XurCallback;

use super::super::declared::{DeclaredHook, Mode, Returned};
use super::super::test_scripts::{load, run_main};

/// The closure `closure`, in a script that starts with `prelude`, as a hook
/// callback.
fn callback(closure: &str, prelude: &str) -> XurCallback {
    let vm = load(&format!("{prelude}\nfn main() -> _ {{ {closure} }}"));
    let closure = run_main(&vm);
    let handle = vm.shared_handle();
    <XurCallback as xur_runtime::FromValue>::from_value(&handle, &closure).unwrap()
}

/// The detour hook `closure` describes.
fn hook_of(closure: &str, prelude: &str) -> Result<DeclaredHook, String> {
    DeclaredHook::from_callback(callback(closure, prelude), Mode::Detour)
}

/// The native types of the arguments and of the return (`None` when the
/// callback doesn't say) of the hook `closure` describes.
fn types_of(closure: &str, prelude: &str) -> (Vec<Type>, Option<Type>) {
    let hook = hook_of(closure, prelude).unwrap();
    let returned = match &hook.ret {
        Returned::Declared(ret) => Some(ret.native.clone()),
        Returned::Unknown => None,
    };
    let arguments = hook
        .params
        .iter()
        .map(|param| param.native.clone())
        .collect();
    (arguments, returned)
}

/// The signature of the hook `closure` describes under `convention`; a
/// return type the callback doesn't state is taken as `void`.
fn signature_of(closure: &str, prelude: &str, convention: CallConv) -> Signature {
    let (arguments, returned) = types_of(closure, prelude);
    Signature::builder()
        .conv(convention)
        .args(arguments)
        .ret(returned.unwrap_or(Type::Void))
        .build()
        .unwrap()
}

/// Where one argument is.
#[derive(Debug, PartialEq, Eq)]
enum Placed {
    /// Its pieces, each in a register or a stack slot.
    In(Vec<Loc>),
    /// A copy in memory, whose address is here.
    ByReference(Loc),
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

fn system_v(closure: &str, prelude: &str) -> CallPlan {
    CallPlan::new(
        &signature_of(closure, prelude, CallConv::SysV64),
        Flavor::Unix,
    )
}

fn windows_x64(closure: &str, prelude: &str) -> CallPlan {
    CallPlan::new(
        &signature_of(closure, prelude, CallConv::Win64),
        Flavor::Msvc,
    )
}

fn one(loc: Loc) -> Placed {
    Placed::In(vec![loc])
}

#[test]
fn a_parameter_is_an_argument_of_its_declared_type() {
    let (arguments, returned) = types_of(
        "|a, b: i8, c: u16, d: i32, e: u64, f: isize, g: f32, h: f64, i: bool, j: *u8| None",
        "",
    );
    assert_eq!(
        arguments,
        [
            // Untyped: a whole integer register.
            Type::I64,
            Type::I8,
            Type::U16,
            Type::I32,
            Type::U64,
            Type::isize(),
            Type::F32,
            Type::F64,
            // One byte, whatever the rest of its register holds.
            Type::U8,
            Type::Pointer,
        ]
    );
    assert_eq!(returned, None);
}

#[test]
fn a_declared_option_return_type_is_what_the_function_returns() {
    let returned = |closure: &str| types_of(closure, "").1;
    assert_eq!(returned("|a| -> Option<i64> { None }"), Some(Type::I64));
    assert_eq!(returned("|a| -> Option<f64> { None }"), Some(Type::F64));
    assert_eq!(returned("|a| -> Option<f32> { None }"), Some(Type::F32));
    assert_eq!(returned("|a| -> Option<*u8> { None }"), Some(Type::Pointer));
    assert_eq!(returned("|a| -> Option<()> { None }"), Some(Type::Void));
    // Nothing declared, or nothing that says what the function returns.
    assert_eq!(returned("|a| None"), None);
    assert_eq!(returned("|a| -> Option<_> { None }"), None);
}

#[test]
fn a_named_function_describes_a_hook_as_a_closure_does() {
    let vm = load("fn detour(a: i32, x: f64) -> Option<f64> { None }\nfn main() -> _ { detour }");
    let function = run_main(&vm);
    let handle = vm.shared_handle();
    let callback = <XurCallback as xur_runtime::FromValue>::from_value(&handle, &function).unwrap();
    let hook = DeclaredHook::from_callback(callback, Mode::Detour).unwrap();
    let arguments: Vec<Type> = hook.params.iter().map(|p| p.native.clone()).collect();
    assert_eq!(arguments, [Type::I32, Type::F64]);
    assert!(matches!(&hook.ret, Returned::Declared(ret) if ret.native == Type::F64));
}

#[test]
fn a_hook_that_rewrites_arguments_never_knows_the_return_type() {
    let hook = DeclaredHook::from_callback(
        callback("|a: i64| -> Option<i64> { None }", ""),
        Mode::RewriteArgs,
    )
    .unwrap();
    assert!(matches!(hook.ret, Returned::Unknown));
}

#[test]
fn a_parameter_of_a_type_no_argument_has_is_refused_by_its_index() {
    for closure in [
        "|a, b: (i64, i64)| None",
        "|a, b: [i64]| None",
        "|a, b: ()| None",
        "|a, b: Option<i64>| None",
        "|a, b: str| None",
        "|a, b: bytes| None",
    ] {
        let error = hook_of(closure, "").err().unwrap_or_default();
        assert!(error.contains("parameter 1"), "{closure}: {error}");
    }
    let error = hook_of("|a| -> Option<str> { None }", "")
        .err()
        .unwrap_or_default();
    assert!(error.contains("return type"), "{error}");
}

#[test]
fn integers_and_floats_take_the_registers_of_their_kind_in_order() {
    let closure = "|a: i64, x: f64, b: i32, y: f32, c| -> Option<f64> { None }";
    let plan = system_v(closure, "");
    assert_eq!(
        placements(&plan),
        [
            one(Loc::Gpr(0)),
            one(Loc::Sse(0)),
            one(Loc::Gpr(1)),
            one(Loc::Sse(1)),
            one(Loc::Gpr(2)),
        ]
    );
    assert!(matches!(&plan.ret, RetPlan::Regs(pieces) if pieces[0].loc == Loc::Sse(0)));
    // Windows x64 numbers its four registers by position, whatever the kind.
    assert_eq!(
        placements(&windows_x64(closure, "")),
        [
            one(Loc::Gpr(0)),
            one(Loc::Sse(1)),
            one(Loc::Gpr(2)),
            one(Loc::Sse(3)),
            one(Loc::Stack(0)),
        ]
    );
}

#[test]
fn arguments_past_the_registers_are_on_the_stack() {
    let closure = "|a, b, c, d, e, f, g, h: i32| -> Option<i64> { None }";
    assert_eq!(
        placements(&system_v(closure, "")),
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
        placements(&windows_x64(closure, "")),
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

#[cfg(feature = "mono")]
#[test]
fn a_struct_of_floats_by_value_is_in_float_registers_or_by_reference() {
    let closure = "|a: f32, position: mono::unity::Vector3, source: i32| -> Option<i64> { None }";
    let prelude = "use std::stub::mono;";
    // System V: x and y share one register, z takes the next.
    assert_eq!(
        placements(&system_v(closure, prelude)),
        [
            one(Loc::Sse(0)),
            Placed::In(vec![Loc::Sse(1), Loc::Sse(2)]),
            one(Loc::Gpr(0)),
        ]
    );
    // Windows x64: twelve bytes fit no register, so the caller passes the
    // address of a copy.
    assert_eq!(
        placements(&windows_x64(closure, prelude)),
        [
            one(Loc::Sse(0)),
            Placed::ByReference(Loc::Gpr(1)),
            one(Loc::Gpr(2)),
        ]
    );
}

#[cfg(feature = "mono")]
#[test]
fn a_struct_by_value_with_no_register_left_is_on_the_stack() {
    let closure = "|a: f64, b: f64, c: f64, d: f64, e: f64, f: f64, g: f64, position: mono::unity::Vector3| -> Option<i64> { None }";
    let placed = placements(&system_v(closure, "use std::stub::mono;"));
    // One float register is left, and the struct needs two: all of it goes
    // on the stack.
    assert_eq!(
        placed[7],
        Placed::In(vec![Loc::Stack(0), Loc::Stack(8)]),
        "{placed:?}"
    );
}

#[cfg(all(feature = "hao-runtime", feature = "xur-decimal"))]
#[test]
fn a_decimal_is_sixteen_bytes_in_two_integer_registers_or_by_reference() {
    let prelude = "use std::decimal;";
    let closure = "|this, amount: decimal::Decimal, dry_run: bool| -> Option<i64> { None }";
    let (arguments, _) = types_of(closure, prelude);
    assert_eq!(
        arguments[1].layout(hooking::native::DataModel::host()).size,
        16
    );
    assert_eq!(
        placements(&system_v(closure, prelude)),
        [
            one(Loc::Gpr(0)),
            Placed::In(vec![Loc::Gpr(1), Loc::Gpr(2)]),
            one(Loc::Gpr(3)),
        ]
    );
    assert_eq!(
        placements(&windows_x64(closure, prelude)),
        [
            one(Loc::Gpr(0)),
            Placed::ByReference(Loc::Gpr(1)),
            one(Loc::Gpr(2)),
        ]
    );
    // With one integer register left, both halves go on the stack.
    let late = "|a, b, c, d, e, amount: decimal::Decimal| -> Option<i64> { None }";
    assert_eq!(
        placements(&system_v(late, prelude))[5],
        Placed::In(vec![Loc::Stack(0), Loc::Stack(8)])
    );
}

/// The saved registers: what a hook reads when its callback doesn't say
/// what the function returns.
#[cfg(target_arch = "x86_64")]
mod saved_registers {
    use super::super::super::{HookEntry, registers};
    use super::{callback, hook_of};
    use hooking::ArgSlot;

    /// The saved register of each argument of the hook `closure` describes.
    fn slots(closure: &str, prelude: &str) -> Result<Vec<ArgSlot>, String> {
        let hook = hook_of(closure, prelude)?;
        Ok(registers::signature(&hook.params)?.slots().to_vec())
    }

    /// The same, by the table of argument kinds.
    fn slots_by_kind(closure: &str, prelude: &str) -> Result<Vec<ArgSlot>, String> {
        let entry = HookEntry::callback(callback(closure, prelude))?;
        Ok(entry.signature().slots().to_vec())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_signature_puts_each_argument_where_the_table_of_kinds_does() {
        let mut cases = vec![
            ("|a, b, c| None", ""),
            ("|a: i8, b: i16, c: i32, d: i64, e: isize, f: u8| None", ""),
            ("|a: u16, b: u32, c: u64, d: usize| None", ""),
            ("|a: bool, b: *u8| None", ""),
            ("|a: f32, b: f64| None", ""),
            ("|a: i64, x: f64, b: i64, y: f32, c| None", ""),
            (
                "|a, b, c, d, e, f, s: f64, t: f64, u: f64, v: f64, w: f64, x: f64, y: f64, z: f32| None",
                "",
            ),
            ("|| None", ""),
        ];
        if cfg!(feature = "hao-runtime") {
            cases.push((
                "|this: coreclr::ManagedObject, x: f32, other: coreclr::ManagedObject| None",
                "use std::stub::coreclr;",
            ));
        }
        if cfg!(feature = "mono") {
            cases.push((
                "|this: mono::Object, x: f64, other: mono::Object| None",
                "use std::stub::mono;",
            ));
        }
        if cfg!(all(feature = "hao-runtime", feature = "xur-decimal")) {
            cases.push((
                "|this, amount: decimal::Decimal, dry_run| None",
                "use std::decimal;",
            ));
            cases.push((
                "|a, b, c, d, amount: decimal::Decimal| None",
                "use std::decimal;",
            ));
        }
        for (closure, prelude) in cases {
            let by_kind = slots_by_kind(closure, prelude).unwrap();
            assert!(!by_kind.contains(&ArgSlot::Stack), "{closure}");
            assert_eq!(slots(closure, prelude).unwrap(), by_kind, "{closure}");
        }
    }

    #[test]
    fn an_argument_on_the_stack_needs_the_return_type() {
        for (closure, argument) in [
            ("|a, b, c, d, e, f, g| None", "argument 6"),
            (
                "|s: f64, t: f64, u: f64, v: f64, w: f64, x: f64, y: f64, z: f64, last: f32| None",
                "argument 8",
            ),
        ] {
            let error = slots(closure, "").err().unwrap_or_default();
            assert!(error.contains(argument), "{closure}: {error}");
            assert!(error.contains("stack"), "{closure}: {error}");
            assert!(error.contains("-> Option<R>"), "{closure}: {error}");
            assert!(error.contains("hook_as::<fn"), "{closure}: {error}");
        }
        // The same arguments with the return type stated make a signature.
        assert!(hook_of("|a, b, c, d, e, f, g| -> Option<i64> { None }", "").is_ok());
    }

    #[cfg(all(target_os = "linux", feature = "hao-runtime", feature = "xur-decimal"))]
    #[test]
    fn a_decimal_with_one_register_left_needs_the_return_type() {
        let error = slots(
            "|a, b, c, d, e, amount: decimal::Decimal| None",
            "use std::decimal;",
        )
        .err()
        .unwrap_or_default();
        assert!(error.contains("argument 5"), "{error}");
        assert!(error.contains("stack"), "{error}");
    }

    #[cfg(feature = "mono")]
    #[test]
    fn a_struct_the_saved_registers_do_not_hold_needs_the_return_type() {
        let error = slots(
            "|this, position: mono::unity::Vector3| None",
            "use std::stub::mono;",
        )
        .err()
        .unwrap_or_default();
        assert!(error.contains("argument 1"), "{error}");
        assert!(error.contains("struct"), "{error}");
        assert!(error.contains("hook_as::<fn"), "{error}");
    }
}
