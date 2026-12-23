//! Hooks on methods the saved registers can't describe: a struct passed or
//! returned by value, and arguments on the stack. These are native hooks,
//! which read each argument where the calling convention puts it and call
//! the original themselves. A struct is the `bytes` of its fields.

use std::hint::black_box;
use std::sync::atomic::{AtomicI64, Ordering};

use hao_il2cpp_runtime::element;
use hooking::native::Type;
use xur_runtime::Value;
use xur_vm::Vm;

use super::super::hook::install;
use super::super::signature::{ManagedType, MethodDescription, struct_of};
use super::{METHOD_INFO, MODULES};
use crate::stub::native_hook::declared::InstalledHook;
use crate::stub::native_hook::test_scripts::{load, run_main};

fn plain(element: i32) -> ManagedType {
    ManagedType::of_element(element, false, None).unwrap()
}

/// A value type with `fields` (offset and type each), `size` bytes long.
fn value_type(fields: &[(usize, Type)], size: usize) -> ManagedType {
    let layout = Type::Struct(struct_of(fields, size));
    ManagedType::of_element(element::VALUETYPE, false, Some(layout)).unwrap()
}

/// `UnityEngine.Vector3`.
fn vector3() -> ManagedType {
    value_type(&[(0, Type::F32), (4, Type::F32), (8, Type::F32)], 12)
}

/// Three 64-bit integers.
fn three_longs() -> ManagedType {
    value_type(&[(0, Type::I64), (8, Type::I64), (16, Type::I64)], 24)
}

fn method(
    is_instance: bool,
    parameters: &[(&str, ManagedType)],
    return_type: ManagedType,
) -> MethodDescription {
    MethodDescription {
        signature: "a method".to_owned(),
        is_instance,
        parameters: parameters
            .iter()
            .map(|(name, ty)| ((*name).to_owned(), ty.clone()))
            .collect(),
        return_type,
    }
}

/// An applied hook, removed when dropped, and the VM its callback runs on.
struct Applied {
    hook: InstalledHook,
    _vm: Vm,
}

impl Drop for Applied {
    fn drop(&mut self) {
        // SAFETY: no call of the target is running.
        unsafe { self.hook.remove_hook() }.unwrap();
    }
}

/// Hooks `target`, the compiled code of `method`, with the callback the
/// script's `main` returns.
fn hook(target: *mut u8, method: &MethodDescription, script: &str) -> Applied {
    let vm = load(&format!("{MODULES}{script}"));
    let callback = run_main(&vm);
    let mut hook = install(target, method, vm.shared_handle(), callback).unwrap();
    assert!(
        matches!(hook, InstalledHook::Native(_)),
        "a method the registers can't describe is a native hook"
    );
    // SAFETY: `target` is a function of this file taking `method`'s
    // parameters.
    unsafe { hook.apply_hook() }.unwrap();
    Applied { hook, _vm: vm }
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Debug)]
struct Vector3 {
    x: f32,
    y: f32,
    z: f32,
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Debug)]
struct ThreeLongs {
    a: i64,
    b: i64,
    c: i64,
}

#[inline(never)]
extern "C" fn teleport(
    this: usize,
    delay: f32,
    position: Vector3,
    source: i32,
    _method: *const u8,
) -> i64 {
    black_box(
        this as i64 * 1_000_000
            + (delay * 10.0) as i64 * 100_000
            + (position.x + position.y * 10.0 + position.z * 100.0) as i64 * 10
            + source as i64,
    )
}

#[test]
fn a_struct_argument_is_its_bytes_and_can_be_replaced() {
    let _hook = hook(
        teleport as *mut u8,
        &method(
            true,
            &[
                ("delay", plain(element::R4)),
                ("position", vector3()),
                ("source", plain(element::I4)),
            ],
            plain(element::I8),
        ),
        r#"
fn main() -> _ {
    |ctx| {
        let position = ctx.arg("position");
        if position.len() != 12 { return Some(-1); }
        if ctx.arg("source") == 1 {
            // Override, from the struct's fields.
            Some(position.read_f32_le(0) + position.read_f32_le(4) + position.read_f32_le(8))
        } else if ctx.arg("source") == 2 {
            // Move the target up, and let the method run.
            position.write_f32_le(8, 9.0);
            ctx.set_arg("position", position);
            None
        } else {
            None
        }
    }
}
"#,
    );
    let call: extern "C" fn(usize, f32, Vector3, i32, *const u8) -> i64 = black_box(teleport);
    let position = Vector3 {
        x: 1.0,
        y: 2.0,
        z: 3.0,
    };
    // A float override of a method returning a long is truncated.
    assert_eq!(call(7, 0.5, position, 1, METHOD_INFO), 6);
    assert_eq!(
        call(7, 0.5, position, 2, METHOD_INFO),
        7_000_000 + 500_000 + 9210 + 2
    );
    assert_eq!(
        call(7, 0.5, position, 3, METHOD_INFO),
        7_000_000 + 500_000 + 3210 + 3
    );
}

#[inline(never)]
extern "C" fn spread(
    this: usize,
    a: i32,
    b: i32,
    c: i32,
    d: i32,
    e: i32,
    f: i64,
    g: f64,
    _method: *const u8,
) -> i64 {
    black_box(this as i64 + (a + b + c + d + e) as i64 * 10 + f * 1000 + (g * 100.0) as i64)
}

#[test]
fn arguments_on_the_stack_are_read_replaced_and_passed_on() {
    // `this` and five integers fill the integer registers: `f` and the
    // `MethodInfo*` are on the stack.
    let _hook = hook(
        spread as *mut u8,
        &method(
            true,
            &[
                ("a", plain(element::I4)),
                ("b", plain(element::I4)),
                ("c", plain(element::I4)),
                ("d", plain(element::I4)),
                ("e", plain(element::I4)),
                ("f", plain(element::I8)),
                ("g", plain(element::R8)),
            ],
            plain(element::I8),
        ),
        r#"
fn main() -> _ {
    |ctx| {
        let f = ctx.arg("f");
        if ctx.args().len() != 8 { return Some(-1); }
        if f == -5 {
            Some(f * 2)
        } else if f == 6 {
            ctx.set_arg(6, 60);
            ctx.set_arg("g", 0.5);
            // The original's own result, from inside the callback.
            Some(ctx.call() + 1)
        } else if f == 7 {
            ctx.set_arg("a", 100);
            None
        } else {
            None
        }
    }
}
"#,
    );
    let call: extern "C" fn(usize, i32, i32, i32, i32, i32, i64, f64, *const u8) -> i64 =
        black_box(spread);
    assert_eq!(call(1, 1, 1, 1, 1, 1, -5, 0.25, METHOD_INFO), -10);
    assert_eq!(
        call(1, 1, 1, 1, 1, 1, 6, 0.25, METHOD_INFO),
        1 + 50 + 60_000 + 50 + 1
    );
    assert_eq!(
        call(1, 1, 1, 1, 1, 1, 7, 0.25, METHOD_INFO),
        1 + 1040 + 7000 + 25
    );
    assert_eq!(
        call(1, 1, 1, 1, 1, 1, 8, 0.25, METHOD_INFO),
        1 + 50 + 8000 + 25
    );
}

#[inline(never)]
extern "C" fn bounds(this: usize, scale: i32, _method: *const u8) -> ThreeLongs {
    black_box(ThreeLongs {
        a: this as i64,
        b: scale as i64 * 2,
        c: scale as i64 * 3,
    })
}

#[test]
fn a_struct_returned_through_a_hidden_pointer_passes_through_and_is_overridden() {
    let _hook = hook(
        bounds as *mut u8,
        &method(true, &[("scale", plain(element::I4))], three_longs()),
        r#"
fn main() -> _ {
    |ctx| {
        if ctx.arg("scale") == 1 {
            let returned = ctx.call();
            if returned.len() != 24 { return Some(returned); }
            // The original's struct, with its last field changed.
            returned.write_i64_le(16, returned.read_i64_le(8) + 40);
            Some(returned)
        } else if ctx.arg("scale") == 2 {
            ctx.set_arg("scale", 10);
            None
        } else {
            None
        }
    }
}
"#,
    );
    let call: extern "C" fn(usize, i32, *const u8) -> ThreeLongs = black_box(bounds);
    assert_eq!(call(5, 1, METHOD_INFO), ThreeLongs { a: 5, b: 2, c: 42 });
    assert_eq!(call(5, 2, METHOD_INFO), ThreeLongs { a: 5, b: 20, c: 30 });
    assert_eq!(call(5, 3, METHOD_INFO), ThreeLongs { a: 5, b: 6, c: 9 });
}

#[inline(never)]
extern "C" fn position_of(this: usize, _method: *const u8) -> Vector3 {
    black_box(Vector3 {
        x: this as f32,
        y: 2.0,
        z: 3.0,
    })
}

#[test]
fn a_struct_returned_in_registers_passes_through_and_is_overridden() {
    let _hook = hook(
        position_of as *mut u8,
        &method(true, &[], vector3()),
        r#"
fn main() -> _ {
    |ctx| {
        if ctx.arg(0).address() == 1 {
            let position = ctx.call();
            position.write_f32_le(4, 20.0);
            Some(position)
        } else if ctx.arg(0).address() == 2 {
            // Not a value of the return type: the method returns zeroes.
            Some(hooking::Skip())
        } else {
            None
        }
    }
}
"#,
    );
    let call: extern "C" fn(usize, *const u8) -> Vector3 = black_box(position_of);
    assert_eq!(
        call(1, METHOD_INFO),
        Vector3 {
            x: 1.0,
            y: 20.0,
            z: 3.0
        }
    );
    assert_eq!(
        call(2, METHOD_INFO),
        Vector3 {
            x: 0.0,
            y: 0.0,
            z: 0.0
        }
    );
    assert_eq!(
        call(3, METHOD_INFO),
        Vector3 {
            x: 3.0,
            y: 2.0,
            z: 3.0
        }
    );
}

static MOVES: AtomicI64 = AtomicI64::new(0);

#[inline(never)]
extern "C" fn move_to(position: Vector3, _method: *const u8) {
    MOVES.fetch_add(black_box(position.z as i64), Ordering::Relaxed);
}

#[test]
fn a_struct_of_the_wrong_size_is_not_written_and_a_raising_callback_runs_the_original() {
    let _hook = hook(
        move_to as *mut u8,
        &method(false, &[("position", vector3())], plain(element::VOID)),
        r#"
fn main() -> _ {
    |ctx| {
        let z = ctx.arg(0).read_f32_le(8);
        if z == 1.0 {
            // Four bytes are not a Vector3: the argument stays as it was.
            ctx.set_arg(0, b"\x00\x00\x00\x00");
            None
        } else if z == 2.0 {
            [0][5];
            None
        } else {
            Some(hooking::Skip())
        }
    }
}
"#,
    );
    let call: extern "C" fn(Vector3, *const u8) = black_box(move_to);
    let at = |z| Vector3 { x: 0.0, y: 0.0, z };
    call(at(1.0), METHOD_INFO);
    assert_eq!(MOVES.swap(0, Ordering::Relaxed), 1);
    call(at(2.0), METHOD_INFO);
    assert_eq!(MOVES.swap(0, Ordering::Relaxed), 2);
    call(at(3.0), METHOD_INFO);
    assert_eq!(MOVES.swap(0, Ordering::Relaxed), 0);
}

#[inline(never)]
extern "C" fn late(position: Vector3, step: i64, _method: *const u8) -> i64 {
    black_box(position.x as i64 + step)
}

#[test]
fn a_context_kept_past_a_native_hook_raises_and_its_arguments_stay_readable() {
    let vm = load(&format!(
        "{MODULES}{}",
        r#"
fn main() -> _ {
    let kept = cell::new(None);
    (
        |ctx| { kept.set(Some(ctx)); None },
        || kept.get().unwrap().arg("step"),
        || kept.get().unwrap().call(),
        || kept.get().unwrap().set_arg("step", 1),
    )
}
"#
    ));
    let Value::Tuple(closures) = run_main(&vm) else {
        panic!("main returns a tuple");
    };
    let handle = vm.shared_handle();
    let description = method(
        false,
        &[("position", vector3()), ("step", plain(element::I8))],
        plain(element::I8),
    );
    let mut hook = install(
        late as *mut u8,
        &description,
        handle.clone(),
        closures[0].clone(),
    )
    .unwrap();
    assert!(matches!(hook, InstalledHook::Native(_)));
    // SAFETY: `late` takes the described parameters.
    unsafe { hook.apply_hook() }.unwrap();
    let call: extern "C" fn(Vector3, i64, *const u8) -> i64 = black_box(late);
    let position = Vector3 {
        x: 1.0,
        y: 0.0,
        z: 0.0,
    };
    assert_eq!(call(position, 41, METHOD_INFO), 42);
    // The argument values are the script's to keep.
    assert_eq!(
        handle.call_closure(&closures[1], &[]).unwrap(),
        Value::int(41)
    );
    // The call itself is over.
    for after in [&closures[2], &closures[3]] {
        let error = handle.call_closure(after, &[]).unwrap_err();
        assert!(
            error.message().contains("has returned"),
            "{}",
            error.message()
        );
    }
    // SAFETY: no call of the target is running.
    unsafe { hook.remove_hook() }.unwrap();
}
