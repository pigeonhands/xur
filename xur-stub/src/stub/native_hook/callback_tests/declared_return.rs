//! Hooks whose callback also says what the function returns
//! (`-> Option<R>`): these read every argument where the convention puts
//! it, the stack included, and structs by value. Also the parameter types a
//! hook reads at their own width whether it knows the return type or not.

use super::super::test_scripts::{load, run_main_text};
use std::hint::black_box;
use std::sync::atomic::{AtomicI64, Ordering};
use xur_vm::Vm;

/// Runs a script, starting with `prelude`, that hooks `target` with the
/// callback `detour` and applies the hook.
fn hooked_with(prelude: &str, target: usize, detour: &str) -> Vm {
    let vm = load(&format!(
        r#"
use std::fmt;
use std::stub::hooking;
{prelude}

fn main() -> str {{
    match hooking::create({target}, {detour}) {{
        Ok(hook) => {{ hook.apply().unwrap(); "" }},
        Err(e) => fmt::format("{{}}", e),
    }}
}}
"#
    ));
    match run_main_text(&vm).as_str() {
        "" => vm,
        error => panic!("{error}"),
    }
}

fn hooked(target: usize, detour: &str) -> Vm {
    hooked_with("", target, detour)
}

target!(eight_integers(
    a: i64, b: i64, c: i64, d: i64, e: i64, f: i64, g: i64, h: i32
) -> i64 = a + b * 2 + c * 3 + d * 4 + e * 5 + f * 6 + g * 7 + h as i64 * 8);

#[test]
fn integer_arguments_on_the_stack_are_read_and_reach_the_original() {
    let _vm = hooked(
        eight_integers as *const () as usize,
        "|a, b, c, d, e, f, g, h: i32| -> Option<i64> { \
         if g == 70 && h == -8 { Some(a * 1000 + g) } else { None } }",
    );
    let call: extern "C" fn(i64, i64, i64, i64, i64, i64, i64, i32) -> i64 =
        black_box(eight_integers);
    assert_eq!(call(1, 2, 3, 4, 5, 6, 70, -8), 1070);
    // `None`: the original runs with all eight as they were.
    assert_eq!(
        call(1, 2, 3, 4, 5, 6, 7, 8),
        1 + 4 + 9 + 16 + 25 + 36 + 49 + 64
    );
}

target!(ten_floats(
    a: f64, b: f64, c: f64, d: f64, e: f64, f: f64, g: f64, h: f64, i: f64, j: f32
) -> f64 = a + b + c + d + e + f + g + h + i * 100.0 + j as f64 * 1000.0);

#[test]
fn float_arguments_on_the_stack_are_read_and_reach_the_original() {
    let _vm = hooked(
        ten_floats as *const () as usize,
        "|a: f64, b: f64, c: f64, d: f64, e: f64, f: f64, g: f64, h: f64, i: f64, j: f32| \
         -> Option<f64> { if i == 9.5 && j == 0.25 { Some(i + i) } else { None } }",
    );
    let call: extern "C" fn(f64, f64, f64, f64, f64, f64, f64, f64, f64, f32) -> f64 =
        black_box(ten_floats);
    assert_eq!(
        call(1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 9.5, 0.25),
        19.0
    );
    assert_eq!(
        call(1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 2.0, 0.5),
        8.0 + 200.0 + 500.0
    );
}

/// `UnityEngine.Vector3`, as compiled code takes one by value.
#[cfg(feature = "mono")]
#[repr(C)]
#[derive(Clone, Copy)]
struct Vector3 {
    x: f32,
    y: f32,
    z: f32,
}

#[cfg(feature = "mono")]
target!(strike(power: f32, at: Vector3, source: i32) -> i64 =
    (power * 1000.0) as i64 + (at.x + at.y * 10.0 + at.z * 100.0) as i64 + source as i64 * 100000);

#[cfg(feature = "mono")]
#[test]
fn a_struct_by_value_between_a_float_and_an_integer_is_read() {
    let _vm = hooked_with(
        "use std::stub::mono;",
        strike as *const () as usize,
        "|power: f32, at: mono::unity::Vector3, source: i32| -> Option<i64> { \
         if source == 3 && at.x() == 1.0 && at.y() == 2.0 && at.z() == 3.0 && power == 0.5 \
         { Some(42) } else { None } }",
    );
    let call: extern "C" fn(f32, Vector3, i32) -> i64 = black_box(strike);
    let at = Vector3 {
        x: 1.0,
        y: 2.0,
        z: 3.0,
    };
    assert_eq!(call(0.5, at, 3), 42);
    assert_eq!(call(0.5, at, 4), 500 + 321 + 400000);
}

#[cfg(feature = "mono")]
target!(far_strike(
    a: f64, b: f64, c: f64, d: f64, e: f64, f: f64, g: f64, at: Vector3
) -> f64 = a + b + c + d + e + f + g + (at.x + at.y * 10.0 + at.z * 100.0) as f64);

#[cfg(feature = "mono")]
#[test]
fn a_struct_by_value_on_the_stack_is_read() {
    let _vm = hooked_with(
        "use std::stub::mono;",
        far_strike as *const () as usize,
        "|a: f64, b: f64, c: f64, d: f64, e: f64, f: f64, g: f64, at: mono::unity::Vector3| \
         -> Option<f64> { if at.z() == 3.0 { Some(at.x() + at.y()) } else { None } }",
    );
    let call: extern "C" fn(f64, f64, f64, f64, f64, f64, f64, Vector3) -> f64 =
        black_box(far_strike);
    let at = |z| Vector3 { x: 1.0, y: 2.0, z };
    assert_eq!(call(0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, at(3.0)), 3.0);
    assert_eq!(
        call(1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, at(4.0)),
        7.0 + 421.0
    );
}

/// `System.Decimal`'s 16 bytes, as compiled code takes one by value.
#[cfg(all(feature = "hao-runtime", feature = "xur-decimal"))]
#[repr(C)]
#[derive(Clone, Copy)]
struct Decimal {
    /// The flags (scale and sign) in the low half, the high 32 bits of the
    /// 96-bit integer in the high half.
    flags_and_high: u64,
    /// The low 64 bits of the integer.
    low: u64,
}

#[cfg(all(feature = "hao-runtime", feature = "xur-decimal"))]
target!(late_decimal(a: i64, b: i64, c: i64, d: i64, e: i64, amount: Decimal) -> i64 =
    a + b + c + d + e + amount.low as i64 * 100);

#[cfg(all(feature = "hao-runtime", feature = "xur-decimal"))]
#[test]
fn a_decimal_with_one_register_left_is_read_from_the_stack() {
    let _vm = hooked_with(
        "use std::decimal;",
        late_decimal as *const () as usize,
        "|a, b, c, d, e, amount: decimal::Decimal| -> Option<i64> { \
         if amount.to_float().unwrap() > 10.0 { Some(e) } else { None } }",
    );
    let call: extern "C" fn(i64, i64, i64, i64, i64, Decimal) -> i64 = black_box(late_decimal);
    // `units` tenths.
    let tenths = |units| Decimal {
        flags_and_high: 1 << 16,
        low: units,
    };
    assert_eq!(call(1, 1, 1, 1, 77, tenths(125)), 77);
    assert_eq!(call(1, 1, 1, 1, 1, tenths(95)), 5 + 9500);
}

target!(halves(a: f32) -> f32 = a * 0.5);
target!(halves_with_no_return_type(a: f32) -> f32 = a * 0.25);

#[test]
fn a_float_parameter_keeps_its_width_so_an_override_of_a_float_function_is_a_float() {
    let _declared = hooked(
        halves as *const () as usize,
        "|a: f32| -> Option<f32> { if a > 10.0 { Some(a + a) } else { None } }",
    );
    let call: extern "C" fn(f32) -> f32 = black_box(halves);
    assert_eq!(call(16.0), 32.0);
    assert_eq!(call(4.0), 2.0);
    // With no return type, the value's own width picks the register's.
    let _undeclared = hooked(
        halves_with_no_return_type as *const () as usize,
        "|a: f32| if a > 10.0 { Some(a + a) } else { None }",
    );
    let call: extern "C" fn(f32) -> f32 = black_box(halves_with_no_return_type);
    assert_eq!(call(16.0), 32.0);
    assert_eq!(call(4.0), 1.0);
}

target!(quarters(a: f32) -> f32 = a * 0.25);

#[test]
fn an_override_is_returned_as_the_type_the_callback_says_the_function_returns() {
    // The literal is a 64-bit float; the function returns a `float`.
    let _vm = hooked(
        quarters as *const () as usize,
        "|a: f32| -> Option<f32> { if a > 10.0 { Some(1.5) } else { None } }",
    );
    let call: extern "C" fn(f32) -> f32 = black_box(quarters);
    assert_eq!(call(16.0), 1.5);
    assert_eq!(call(4.0), 1.0);
}

/// Twelve bytes of floats: returned in two float registers on System V.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Debug)]
struct Trio {
    x: f32,
    y: f32,
    z: f32,
}

target!(trio_of(a: f32) -> Trio = Trio { x: a, y: a * 2.0, z: a * 3.0 });

#[test]
fn a_hook_whose_arguments_are_all_in_registers_resumes_the_original_whatever_it_returns() {
    // The callback's return type is wrong for the function. `None` still
    // gives the original's own result: the hook doesn't call the original
    // itself while it can read every argument from a register.
    let _vm = hooked(
        trio_of as *const () as usize,
        "|a: f32| -> Option<i64> { None }",
    );
    let call: extern "C" fn(f32) -> Trio = black_box(trio_of);
    assert_eq!(
        call(1.5),
        Trio {
            x: 1.5,
            y: 3.0,
            z: 4.5
        }
    );
}

target!(flagged(flag: bool, n: i64) -> i64 = if flag { n } else { -n });

#[test]
fn a_bool_parameter_is_the_low_byte_of_its_register() {
    let _vm = hooked(
        flagged as *const () as usize,
        "|flag: bool, n| if flag { None } else { Some(0) }",
    );
    // SAFETY: a `bool` is passed in the low byte of the register this
    // passes whole; the function reads only that byte.
    let call: extern "C" fn(u64, i64) -> i64 =
        unsafe { std::mem::transmute::<extern "C" fn(bool, i64) -> i64, _>(black_box(flagged)) };
    assert_eq!(call(0x100, 5), 0);
    assert_eq!(call(0x101, 5), 5);
}

target!(signed(a: i32, b: i16) -> i64 = a as i64 * 2 + b as i64);

#[test]
fn a_negative_narrow_integer_is_read_as_negative() {
    let _vm = hooked(
        signed as *const () as usize,
        "|a: i32, b: i16| if a == -1 && b == -2 { Some(7) } else { None }",
    );
    let call: extern "C" fn(i32, i16) -> i64 = black_box(signed);
    assert_eq!(call(-1, -2), 7);
    assert_eq!(call(-2, -2), -6);
}

target!(unsigned(a: u64) -> i64 = (a >> 60) as i64);

#[test]
fn a_u64_parameter_holds_values_past_the_signed_range() {
    let _vm = hooked(
        unsigned as *const () as usize,
        "|a: u64| if a > 9223372036854775807 { Some(100) } else { None }",
    );
    let call: extern "C" fn(u64) -> i64 = black_box(unsigned);
    assert_eq!(call(u64::MAX), 100);
    assert_eq!(call(1 << 60), 1);
}

target!(points(p: *const u8, n: i64) -> *const u8 = (p as usize + n as usize + 0x10) as *const u8);

#[test]
fn a_pointer_parameter_is_read_and_returned_as_a_pointer() {
    let _vm = hooked(
        points as *const () as usize,
        "|p: *u8, n| -> Option<*u8> { if n == 0 { Some(p) } else { None } }",
    );
    let call: extern "C" fn(*const u8, i64) -> *const u8 = black_box(points);
    assert_eq!(call(0x5000 as *const u8, 0) as usize, 0x5000);
    assert_eq!(call(0x5000 as *const u8, 1) as usize, 0x5011);
}

static RAN: AtomicI64 = AtomicI64::new(0);

target!(runs(a: i64, _b: i64, _c: i64, _d: i64, _e: i64, _f: i64, g: i64) -> () = {
    RAN.fetch_add(a + g, Ordering::Relaxed);
});

#[test]
fn some_of_unit_skips_a_void_function_whose_return_type_is_declared() {
    let _vm = hooked(
        runs as *const () as usize,
        "|a, b, c, d, e, f, g| -> Option<()> { if g == 0 { Some(()) } else { None } }",
    );
    let call: extern "C" fn(i64, i64, i64, i64, i64, i64, i64) = black_box(runs);
    call(1, 0, 0, 0, 0, 0, 0);
    assert_eq!(RAN.load(Ordering::Relaxed), 0);
    call(1, 0, 0, 0, 0, 0, 10);
    assert_eq!(RAN.load(Ordering::Relaxed), 11);
}

target!(failing(a: i64, _b: i64, _c: i64, _d: i64, _e: i64, _f: i64, g: i64) -> i64 = a + g);

#[test]
fn a_raising_callback_with_a_declared_return_type_leaves_the_call_to_the_original() {
    let _vm = hooked(
        failing as *const () as usize,
        "|a, b, c, d, e, f, g| -> Option<i64> { [1][g]; None }",
    );
    let call: extern "C" fn(i64, i64, i64, i64, i64, i64, i64) -> i64 = black_box(failing);
    assert_eq!(call(1, 0, 0, 0, 0, 0, 40), 41);
}
