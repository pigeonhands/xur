//! Hooks whose only description of the hooked function is the callback's own
//! parameter types: where each argument is read from, what the callback
//! sees, and what its result does to the call. Every hook here is a real one,
//! on a function of this file, called from Rust.

use super::test_scripts::{load, run_main, run_main_text};
use std::hint::black_box;
use std::sync::atomic::{AtomicI64, Ordering};
use xur_vm::Vm;

/// Defines a hook target. Each test hooks its own: a hook patches the
/// function's code, and tests run in parallel.
macro_rules! target {
    ($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty = $body:expr) => {
        #[inline(never)]
        extern "C" fn $name($($arg: $ty),*) -> $ret {
            black_box($body)
        }
    };
}

/// Runs a script that hooks `target` with the callback `detour` and applies
/// the hook; gives the installation's error text if it fails.
fn hook(target: usize, detour: &str) -> Result<Vm, String> {
    let vm = load(&format!(
        r#"
use std::fmt;
use std::stub::hooking;

fn main() -> str {{
    match hooking::create({target}, {detour}) {{
        Ok(hook) => {{ hook.apply().unwrap(); "" }},
        Err(e) => fmt::format("{{}}", e),
    }}
}}
"#
    ));
    match run_main_text(&vm).as_str() {
        "" => Ok(vm),
        error => Err(error.to_owned()),
    }
}

/// [`hook`], which must install.
fn hooked(target: usize, detour: &str) -> Vm {
    hook(target, detour).unwrap_or_else(|error| panic!("{error}"))
}

target!(six_integers(a: i64, b: i64, c: i64, d: i64, e: i64, f: i64) -> i64 =
    a + b * 2 + c * 3 + d * 4 + e * 5 + f * 6);

#[test]
fn six_integers_arrive_in_order_and_some_overrides_the_return() {
    let _vm = hooked(
        six_integers as *const () as usize,
        "|a, b, c, d, e, f| if a == 1 { Some(a * 100000 + b * 10000 + c * 1000 + d * 100 + e * 10 + f) } else { None }",
    );
    let call: extern "C" fn(i64, i64, i64, i64, i64, i64) -> i64 = black_box(six_integers);
    assert_eq!(call(1, 2, 3, 4, 5, 6), 123456);
    // `None` runs the original with the arguments as they were.
    assert_eq!(call(2, 2, 3, 4, 5, 6), 2 + 4 + 9 + 16 + 25 + 36);
    assert_eq!(call(-7, 0, 0, 0, 0, -1), -13);
}

target!(narrow_signed(a: i8, b: i16, c: i32, d: i64, e: isize) -> i64 =
    a as i64 + b as i64 + c as i64 + d + e as i64);
target!(narrow_unsigned(a: u8, b: u16, c: u32, d: u64, e: usize) -> i64 =
    a as i64 + b as i64 + c as i64 + d as i64 + e as i64);

#[test]
fn an_integer_parameter_of_each_width_reads_a_value_that_fits_it() {
    let _signed = hooked(
        narrow_signed as *const () as usize,
        "|a: i8, b: i16, c: i32, d: i64, e: isize| if a == 1 && b == 2 && c == 3 && d == 4 && e == 5 { Some(12345) } else { None }",
    );
    let call: extern "C" fn(i8, i16, i32, i64, isize) -> i64 = black_box(narrow_signed);
    assert_eq!(call(1, 2, 3, 4, 5), 12345);
    assert_eq!(call(1, 2, 3, 4, 6), 16);
    let _unsigned = hooked(
        narrow_unsigned as *const () as usize,
        "|a: u8, b: u16, c: u32, d: u64, e: usize| if a == 5 && b == 4 && c == 3 && d == 2 && e == 1 { Some(54321) } else { None }",
    );
    let call: extern "C" fn(u8, u16, u32, u64, usize) -> i64 = black_box(narrow_unsigned);
    assert_eq!(call(5, 4, 3, 2, 1), 54321);
    assert_eq!(call(5, 4, 3, 2, 2), 16);
}

target!(whole_register(a: u64, b: i64) -> i64 = (a >> 1) as i64 + b);

#[test]
fn an_untyped_parameter_is_the_whole_register_as_a_signed_integer() {
    let _vm = hooked(
        whole_register as *const () as usize,
        "|a, b| if a == -1 && b == -2 { Some(7) } else { None }",
    );
    let call: extern "C" fn(u64, i64) -> i64 = black_box(whole_register);
    assert_eq!(call(u64::MAX, -2), 7);
    assert_eq!(call(4, 1), 3);
}

target!(doubles(a: f64, b: f64) -> f64 = a * 2.0 + b);
target!(singles(a: f32, b: f32) -> f64 = (a * 2.0 + b) as f64);

#[test]
fn float_parameters_are_read_from_the_float_registers_at_their_width() {
    let _doubles = hooked(
        doubles as *const () as usize,
        "|a: f64, b: f64| if a == 1.5 { Some(a * 100.0 + b) } else { None }",
    );
    let call: extern "C" fn(f64, f64) -> f64 = black_box(doubles);
    assert_eq!(call(1.5, 0.25), 150.25);
    assert_eq!(call(2.0, 0.5), 4.5);
    // The result is widened: the function returns a `double`.
    let _singles = hooked(
        singles as *const () as usize,
        "|a: f32, b: f32| { let wide: f64 = a * 100.0 + b; if a == 1.5 { Some(wide) } else { None } }",
    );
    let call: extern "C" fn(f32, f32) -> f64 = black_box(singles);
    assert_eq!(call(1.5, 0.25), 150.25);
    assert_eq!(call(2.0, 0.5), 4.5);
}

target!(mixed(a: i64, x: f64, b: i64, y: f32, c: i64) -> f64 =
    a as f64 + x * 10.0 + b as f64 * 100.0 + y as f64 * 1000.0 + c as f64 * 10000.0);

#[test]
fn integers_and_floats_are_numbered_separately() {
    let _vm = hooked(
        mixed as *const () as usize,
        "|a: i64, x: f64, b: i64, y: f32, c| if a == 1 && b == 2 && c == 9 && y == 0.25 { Some(x * 4.0) } else { None }",
    );
    let call: extern "C" fn(i64, f64, i64, f32, i64) -> f64 = black_box(mixed);
    assert_eq!(call(1, 0.5, 2, 0.25, 9), 2.0);
    assert_eq!(
        call(1, 0.5, 2, 0.25, 3),
        1.0 + 5.0 + 200.0 + 250.0 + 30000.0
    );
}

target!(every_register(
    a: i64, b: i64, c: i64, d: i64, e: i64, f: i64,
    s: f64, t: f64, u: f64, v: f64, w: f64, x: f64, y: f64, z: f64
) -> f64 = (a + b + c + d + e + f) as f64 + s + t + u + v + w + x + y + z);

#[test]
fn six_integers_and_eight_floats_are_all_in_registers() {
    let _vm = hooked(
        every_register as *const () as usize,
        "|a, b, c, d, e, f, s: f64, t: f64, u: f64, v: f64, w: f64, x: f64, y: f64, z: f64| \
         if a == 1 && f == 6 { Some(s + z * 100.0) } else { None }",
    );
    type All =
        extern "C" fn(i64, i64, i64, i64, i64, i64, f64, f64, f64, f64, f64, f64, f64, f64) -> f64;
    let call: All = black_box(every_register);
    assert_eq!(
        call(1, 2, 3, 4, 5, 6, 0.5, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0),
        700.5
    );
    assert_eq!(
        call(0, 2, 3, 4, 5, 6, 0.5, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0),
        20.0 + 28.5
    );
}

target!(seven_integers(a: i64, b: i64, c: i64, d: i64, e: i64, f: i64, g: i64) -> i64 =
    a + b + c + d + e + f + g);
target!(nine_floats(
    a: f64, b: f64, c: f64, d: f64, e: f64, f: f64, g: f64, h: f64, i: f64
) -> f64 = a + b + c + d + e + f + g + h + i);

#[test]
fn an_argument_past_the_registers_is_read_by_a_callback_with_no_return_type() {
    // The hook never calls the original, so it needs no word on what the
    // function returns: `None` lets it run, and `Some` of an integer
    // returns that.
    let _vm = hooked(
        seven_integers as *const () as usize,
        "|a, b, c, d, e, f, g| if g == 7 { Some(a * 1000 + g) } else { None }",
    );
    let call: extern "C" fn(i64, i64, i64, i64, i64, i64, i64) -> i64 = black_box(seven_integers);
    assert_eq!(call(1, 2, 3, 4, 5, 6, 7), 1007);
    assert_eq!(call(1, 2, 3, 4, 5, 6, 8), 29);
    assert_eq!(call(-1, 0, 0, 0, 0, 0, -9), -10);

    // A float on the stack is passed on untouched, in a function that
    // returns a float, which the hook was not told.
    let _vm = hooked(
        nine_floats as *const () as usize,
        "|a: f64, b: f64, c: f64, d: f64, e: f64, f: f64, g: f64, h: f64, i: f64| None",
    );
    type NineFloats = extern "C" fn(f64, f64, f64, f64, f64, f64, f64, f64, f64) -> f64;
    let call: NineFloats = black_box(nine_floats);
    assert_eq!(call(1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.5), 45.5);
}

target!(not_hooked(a: i64) -> i64 = a + 1);

#[test]
fn a_parameter_type_with_no_native_form_fails_at_install() {
    for parameter in ["(i64, i64)", "[i64]", "()", "Option<i64>", "fn(i64) -> i64"] {
        let error = hook(
            not_hooked as *const () as usize,
            &format!("|a: {parameter}| None"),
        )
        .err()
        .unwrap_or_else(|| panic!("`{parameter}` was accepted"));
        assert!(error.contains("parameter 0"), "{error}");
    }
    assert_eq!(black_box(not_hooked as extern "C" fn(i64) -> i64)(1), 2);
}

target!(returns_integer(a: i64) -> i64 = a + 1);
target!(returns_bool(a: i64) -> bool = a > 100);
target!(returns_pointer(a: i64) -> *const u8 = (a + 0x1000) as *const u8);
target!(returns_double(a: f64) -> f64 = a + 0.5);
target!(returns_single(a: f32) -> f32 = a + 0.5);

#[test]
fn some_returns_its_value_in_the_register_of_the_values_own_kind() {
    let _integer = hooked(
        returns_integer as *const () as usize,
        "|a| if a == 1 { Some(-5) } else { None }",
    );
    let call: extern "C" fn(i64) -> i64 = black_box(returns_integer);
    assert_eq!(call(1), -5);
    assert_eq!(call(2), 3);

    let _bool = hooked(
        returns_bool as *const () as usize,
        "|a| if a == 1 { Some(true) } else { None }",
    );
    let call: extern "C" fn(i64) -> bool = black_box(returns_bool);
    assert!(call(1));
    assert!(!call(2));
    assert!(call(200));

    let _pointer = hooked(
        returns_pointer as *const () as usize,
        "|a| if a == 1 { Some(0x7000) } else { None }",
    );
    let call: extern "C" fn(i64) -> *const u8 = black_box(returns_pointer);
    assert_eq!(call(1) as usize, 0x7000);
    assert_eq!(call(2) as usize, 0x1002);

    let _double = hooked(
        returns_double as *const () as usize,
        "|a: f64| if a == 1.0 { Some(a * 8.0) } else { None }",
    );
    let call: extern "C" fn(f64) -> f64 = black_box(returns_double);
    assert_eq!(call(1.0), 8.0);
    assert_eq!(call(2.0), 2.5);

    // An `f32` value goes back as an `f32`, for a C `float`.
    let _single = hooked(
        returns_single as *const () as usize,
        r#"|a: f32| { let quarter = b"\x00\x00\x80\x3e".read_f32_le(0); if a == 1.0 { Some(quarter) } else { None } }"#,
    );
    let call: extern "C" fn(f32) -> f32 = black_box(returns_single);
    assert_eq!(call(1.0), 0.25);
    assert_eq!(call(2.0), 2.5);
}

static VOID_RUNS: AtomicI64 = AtomicI64::new(0);
target!(returns_nothing(a: i64) -> () = {
    VOID_RUNS.fetch_add(a, Ordering::Relaxed);
});

#[test]
fn some_of_unit_skips_a_void_function_and_none_runs_it() {
    let _vm = hooked(
        returns_nothing as *const () as usize,
        "|a| if a == 1 { Some(()) } else { None }",
    );
    let call: extern "C" fn(i64) = black_box(returns_nothing);
    call(1);
    assert_eq!(VOID_RUNS.load(Ordering::Relaxed), 0);
    call(10);
    assert_eq!(VOID_RUNS.load(Ordering::Relaxed), 10);
}

/// 12 bytes of floats: returned in two float registers.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Debug)]
struct Triple {
    x: f32,
    y: f32,
    z: f32,
}

/// 24 bytes: returned through a pointer the caller passes first.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Debug)]
struct Wide {
    a: i64,
    b: f64,
    c: i64,
}

target!(passes_integer(a: i64) -> i64 = a * 3);
target!(passes_double(a: f64) -> f64 = a * 3.0);
target!(passes_triple(a: f32) -> Triple = Triple { x: a, y: a * 2.0, z: a * 3.0 });
target!(passes_wide(a: i64) -> Wide = Wide { a, b: a as f64 * 0.5, c: a * 7 });

#[test]
fn none_returns_what_the_original_does_whatever_its_return_type() {
    let _integer = hooked(passes_integer as *const () as usize, "|a| None");
    assert_eq!(
        black_box(passes_integer as extern "C" fn(i64) -> i64)(5),
        15
    );
    let _double = hooked(passes_double as *const () as usize, "|a: f64| None");
    assert_eq!(
        black_box(passes_double as extern "C" fn(f64) -> f64)(1.5),
        4.5
    );
    let _triple = hooked(passes_triple as *const () as usize, "|a: f32| None");
    assert_eq!(
        black_box(passes_triple as extern "C" fn(f32) -> Triple)(1.0),
        Triple {
            x: 1.0,
            y: 2.0,
            z: 3.0
        }
    );
    // The callback names the hidden return pointer as the first argument.
    let _wide = hooked(passes_wide as *const () as usize, "|returned, a| None");
    assert_eq!(
        black_box(passes_wide as extern "C" fn(i64) -> Wide)(2),
        Wide {
            a: 2,
            b: 1.0,
            c: 14
        }
    );
}

target!(failing_callback(a: i64) -> i64 = a + 40);

#[test]
fn a_callback_that_raises_leaves_the_call_to_the_original() {
    let _vm = hooked(
        failing_callback as *const () as usize,
        "|a| { let items = [1]; Some(items[a]) }",
    );
    let call: extern "C" fn(i64) -> i64 = black_box(failing_callback);
    assert_eq!(call(0), 1);
    assert_eq!(call(2), 42);
}

target!(counted(a: i64, x: f64) -> i64 = a + x as i64);

#[test]
fn the_callback_runs_once_for_each_call() {
    let target = counted as *const () as usize;
    let vm = load(&format!(
        r#"
use std::cell;
use std::stub::hooking;

fn main() -> fn() -> i64 {{
    let calls = cell::new(0);
    let hook = hooking::create({target}, |a: i64, x: f64| {{
        calls.set(calls.get() + 1);
        None
    }}).unwrap();
    hook.apply().unwrap();
    || calls.get()
}}
"#
    ));
    let calls = run_main(&vm);
    let handle = vm.shared_handle();
    let call: extern "C" fn(i64, f64) -> i64 = black_box(counted);
    assert_eq!(call(1, 2.0), 3);
    assert_eq!(call(2, 3.0), 5);
    let count = handle.call_closure(&calls, &[]).unwrap();
    assert_eq!(count, xur_runtime::Value::int(2));
}

target!(measured_untyped(a: i64, b: i64) -> i64 = a + b);
target!(measured_typed(a: i64, x: f64) -> i64 = a + x as i64);
target!(measured_override(a: i64, b: i64) -> i64 = a + b);
target!(measured_stack(a: i64, b: i64, c: i64, d: i64, e: i64, f: i64, g: i64) -> i64 =
    a + b + c + d + e + f + g);

/// Calls per second through `call`, over enough calls to settle.
fn calls_per_second(mut call: impl FnMut(i64) -> i64) -> f64 {
    const CALLS: i64 = 400_000;
    let mut sum = 0i64;
    for warm_up in 0..CALLS / 10 {
        sum = sum.wrapping_add(call(warm_up));
    }
    let started = std::time::Instant::now();
    for index in 0..CALLS {
        sum = sum.wrapping_add(call(index));
    }
    black_box(sum);
    CALLS as f64 / started.elapsed().as_secs_f64()
}

#[test]
#[ignore = "a measurement: run with --release -- --ignored --nocapture --test-threads 1"]
fn per_call_cost_of_a_callback_hook() {
    let untyped_hook = hooked(measured_untyped as *const () as usize, "|a, b| None");
    let call: extern "C" fn(i64, i64) -> i64 = black_box(measured_untyped);
    let untyped = calls_per_second(|index| call(index, 1));
    drop(untyped_hook);

    let typed_hook = hooked(
        measured_typed as *const () as usize,
        "|a: i64, x: f64| -> Option<i64> { None }",
    );
    let call: extern "C" fn(i64, f64) -> i64 = black_box(measured_typed);
    let typed = calls_per_second(|index| call(index, 1.0));
    drop(typed_hook);

    let override_hook = hooked(measured_override as *const () as usize, "|a, b| Some(1)");
    let call: extern "C" fn(i64, i64) -> i64 = black_box(measured_override);
    let overridden = calls_per_second(|index| call(index, 1));
    drop(override_hook);

    let stack_hook = hooked(
        measured_stack as *const () as usize,
        "|a, b, c, d, e, f, g| -> Option<i64> { None }",
    );
    let call: extern "C" fn(i64, i64, i64, i64, i64, i64, i64) -> i64 = black_box(measured_stack);
    let stack = calls_per_second(|index| call(index, 1, 1, 1, 1, 1, 1));
    drop(stack_hook);
    println!("callback hook, seven integers `-> Option<i64> {{ None }}`: {stack:.0} calls/s");

    println!("callback hook, `|a, b| None`: {untyped:.0} calls/s");
    println!("callback hook, `|a: i64, x: f64| -> Option<i64> {{ None }}`: {typed:.0} calls/s");
    println!("callback hook, `|a, b| Some(1)`: {overridden:.0} calls/s");
}

/// Hooks made from Rust, as a method pointer's `hook` and `hook_args` make
/// them when the runtime gives the method no signature.
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
mod from_a_method_pointer {
    use super::super::code_address;
    use super::super::declared::{DeclaredHook, InstalledHook, Mode, install};
    use super::super::registers;
    use super::super::test_scripts::{callback_from_main, load};
    use std::hint::black_box;
    use xur_runtime::XurCallback;

    /// An applied hook on `target` running `callback` as `mode` says.
    struct Applied(InstalledHook);

    impl Applied {
        fn new(target: *mut u8, callback: XurCallback, mode: Mode) -> Result<Self, String> {
            let hook = DeclaredHook::from_callback(callback, mode)?;
            let mut hook = install(code_address(target).unwrap(), hook)?;
            // SAFETY: each test's callback takes its target's arguments.
            unsafe { hook.apply_hook() }.map_err(|e| e.to_string())?;
            Ok(Self(hook))
        }

        fn remove(mut self) {
            // SAFETY: no call of the target is running.
            unsafe { self.0.remove_hook() }.unwrap();
        }
    }

    /// The register each argument of a hook running `callback` is read from,
    /// or why such a hook can't be made.
    fn argument_registers(callback: XurCallback) -> Result<Vec<Register>, String> {
        let hook = DeclaredHook::from_callback(callback, Mode::Detour)?;
        let signature = registers::signature(&hook.params, None)?;
        signature
            .slots()
            .iter()
            .enumerate()
            .map(|(index, slot)| match slot {
                hooking::ArgSlot::Int(n) => Ok(Register::Integer(*n)),
                hooking::ArgSlot::Sse(n) => Ok(Register::Float(*n)),
                hooking::ArgSlot::IntPair(n) => Ok(Register::IntegerPair(*n)),
                other => Err(format!("argument {index} is in {other:?}")),
            })
            .collect()
    }

    /// Where a hook reads one argument from, on System V.
    #[derive(Debug, PartialEq, Eq, Clone, Copy)]
    enum Register {
        /// Integer argument register `n` (`rdi, rsi, rdx, rcx, r8, r9`).
        Integer(u8),
        /// `xmm<n>`.
        Float(u8),
        /// Integer argument registers `n` and `n + 1`.
        #[cfg_attr(not(feature = "xur-decimal"), allow(dead_code))]
        IntegerPair(u8),
    }

    fn registers_of(closure: &str, prelude: &str) -> Result<Vec<Register>, String> {
        let vm = load(&format!("{prelude}\nfn main() -> _ {{ {closure} }}"));
        argument_registers(callback_from_main(&vm))
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn each_parameter_type_is_read_from_its_register() {
        use Register::{Float, Integer};
        let cases: &[(&str, &[Register])] = &[
            ("|a, b, c| None", &[Integer(0), Integer(1), Integer(2)]),
            (
                "|a: i8, b: i16, c: i32, d: i64, e: isize, f: u8| None",
                &[
                    Integer(0),
                    Integer(1),
                    Integer(2),
                    Integer(3),
                    Integer(4),
                    Integer(5),
                ],
            ),
            (
                "|a: u16, b: u32, c: u64, d: usize| None",
                &[Integer(0), Integer(1), Integer(2), Integer(3)],
            ),
            ("|a: bool, b: *u8| None", &[Integer(0), Integer(1)]),
            ("|a: f32, b: f64| None", &[Float(0), Float(1)]),
            (
                "|a: i64, x: f64, b: i64, y: f32, c| None",
                &[Integer(0), Float(0), Integer(1), Float(1), Integer(2)],
            ),
            (
                "|a, b, c, d, e, f, s: f64, t: f64, u: f64, v: f64, w: f64, x: f64, y: f64, z: f32| None",
                &[
                    Integer(0),
                    Integer(1),
                    Integer(2),
                    Integer(3),
                    Integer(4),
                    Integer(5),
                    Float(0),
                    Float(1),
                    Float(2),
                    Float(3),
                    Float(4),
                    Float(5),
                    Float(6),
                    Float(7),
                ],
            ),
        ];
        for (closure, expected) in cases {
            assert_eq!(registers_of(closure, "").unwrap(), *expected, "{closure}");
        }
    }

    #[cfg(all(target_os = "linux", feature = "hao-runtime"))]
    #[test]
    fn a_coreclr_object_is_read_from_an_integer_register() {
        use Register::{Float, Integer};
        assert_eq!(
            registers_of(
                "|this: coreclr::ManagedObject, x: f32, other: coreclr::ManagedObject| None",
                "use std::stub::coreclr;"
            )
            .unwrap(),
            [Integer(0), Float(0), Integer(1)]
        );
    }

    #[cfg(all(target_os = "linux", feature = "mono"))]
    #[test]
    fn a_mono_object_is_read_from_an_integer_register() {
        use Register::{Float, Integer};
        assert_eq!(
            registers_of(
                "|this: mono::Object, x: f64, other: mono::Object| None",
                "use std::stub::mono;"
            )
            .unwrap(),
            [Integer(0), Float(0), Integer(1)]
        );
    }

    #[cfg(all(target_os = "linux", feature = "hao-runtime", feature = "xur-decimal"))]
    #[test]
    fn a_decimal_is_read_from_two_integer_registers() {
        use Register::{Integer, IntegerPair};
        assert_eq!(
            registers_of(
                "|this, amount: decimal::Decimal, dry_run| None",
                "use std::decimal;"
            )
            .unwrap(),
            [Integer(0), IntegerPair(1), Integer(3)]
        );
        // Only one register is left for the decimal, which goes on the
        // stack whole.
        let error = registers_of(
            "|a, b, c, d, e, amount: decimal::Decimal| None",
            "use std::decimal;",
        )
        .unwrap_err();
        assert!(error.contains("argument 5"), "{error}");
    }

    #[inline(never)]
    extern "C" fn weighed(a: i64, x: f64, b: i64, y: f32) -> f64 {
        black_box(a as f64 + x * 10.0 + b as f64 * 100.0 + y as f64 * 1000.0)
    }

    #[test]
    fn a_rewriting_callback_changes_the_arguments_the_original_runs_with() {
        let vm = load(
            "fn main() -> _ { |a: i64, x: f64, b: i64, y: f32| { \
             (a + 1, x * 2.0, b, if b == 2 { 0.5 } else { y }) } }",
        );
        let hook = Applied::new(
            weighed as *mut u8,
            callback_from_main(&vm),
            Mode::RewriteArgs,
        )
        .unwrap();
        let call: extern "C" fn(i64, f64, i64, f32) -> f64 = black_box(weighed);
        // a + 1, x * 2, y replaced: the original's own result comes back.
        assert_eq!(call(1, 0.25, 2, 4.0), 2.0 + 5.0 + 200.0 + 500.0);
        // y is returned as it came, and so reaches the original untouched.
        assert_eq!(call(1, 0.25, 3, 4.0), 2.0 + 5.0 + 300.0 + 4000.0);
        hook.remove();
        assert_eq!(call(1, 0.25, 2, 4.0), 1.0 + 2.5 + 200.0 + 4000.0);
    }

    #[inline(never)]
    extern "C" fn kept(a: i64, x: f64) -> f64 {
        black_box(a as f64 + x)
    }

    #[test]
    fn a_rewritten_value_of_another_kind_leaves_its_argument_as_it_was() {
        let vm = load(r#"fn main() -> _ { |a: i64, x: f64| ("seven", 0.5) }"#);
        let hook =
            Applied::new(kept as *mut u8, callback_from_main(&vm), Mode::RewriteArgs).unwrap();
        let call: extern "C" fn(i64, f64) -> f64 = black_box(kept);
        assert_eq!(call(3, 100.0), 3.5);
        hook.remove();
    }

    #[inline(never)]
    extern "C" fn detoured(a: i64, x: f64) -> i64 {
        black_box(a + x as i64)
    }

    #[test]
    fn a_detouring_callback_overrides_the_return() {
        let vm =
            load("fn main() -> _ { |a: i64, x: f64| if a == 1 { Some(40 + a) } else { None } }");
        let hook =
            Applied::new(detoured as *mut u8, callback_from_main(&vm), Mode::Detour).unwrap();
        let call: extern "C" fn(i64, f64) -> i64 = black_box(detoured);
        assert_eq!(call(1, 2.0), 41);
        assert_eq!(call(2, 2.0), 4);
        hook.remove();
        assert_eq!(call(1, 2.0), 3);
    }

    /// `System.Decimal`'s 16 bytes, as compiled code takes one by value.
    #[cfg(all(feature = "hao-runtime", feature = "xur-decimal"))]
    mod decimals {
        use super::*;

        #[repr(C)]
        #[derive(Clone, Copy, PartialEq, Debug)]
        struct Decimal {
            /// The flags (scale and sign) in the low half, the high 32 bits
            /// of the 96-bit integer in the high half.
            flags_and_high: u64,
            /// The low 64 bits of the integer.
            low: u64,
        }

        /// The decimal `units / 10^scale`.
        fn decimal(units: u64, scale: u64) -> Decimal {
            Decimal {
                flags_and_high: scale << 16,
                low: units,
            }
        }

        fn scale(amount: Decimal) -> i64 {
            ((amount.flags_and_high >> 16) & 0xff) as i64
        }

        #[inline(never)]
        extern "C" fn heal(this: i64, amount: Decimal, dry_run: i64) -> i64 {
            black_box(this * 1_000_000 + (amount.low as i64) * 100 + scale(amount) * 10 + dry_run)
        }

        #[inline(never)]
        extern "C" fn heal_unchanged(this: i64, amount: Decimal, dry_run: i64) -> i64 {
            black_box(this * 1_000_000 + (amount.low as i64) * 100 + scale(amount) * 10 - dry_run)
        }

        const PRELUDE: &str = "use std::decimal;\n";

        #[test]
        fn a_decimal_by_value_is_read_and_rewritten() {
            let vm = load(&format!(
                "{PRELUDE}fn main() -> _ {{ |this, amount: decimal::Decimal, dry_run| \
                 (this, amount.add(amount).unwrap(), dry_run + 1) }}"
            ));
            let hook =
                Applied::new(heal as *mut u8, callback_from_main(&vm), Mode::RewriteArgs).unwrap();
            let call: extern "C" fn(i64, Decimal, i64) -> i64 = black_box(heal);
            // 12.5 doubled is 25.0: 250 units at scale 1.
            assert_eq!(call(3, decimal(125, 1), 4), 3_000_000 + 25_000 + 10 + 5);
            hook.remove();
            assert_eq!(call(3, decimal(125, 1), 4), 3_000_000 + 12_500 + 10 + 4);
        }

        #[test]
        fn a_decimal_returned_as_it_came_keeps_its_bits() {
            let vm = load(&format!(
                "{PRELUDE}fn main() -> _ {{ |this, amount: decimal::Decimal, dry_run| \
                 (this, amount, dry_run) }}"
            ));
            let hook = Applied::new(
                heal_unchanged as *mut u8,
                callback_from_main(&vm),
                Mode::RewriteArgs,
            )
            .unwrap();
            let call: extern "C" fn(i64, Decimal, i64) -> i64 = black_box(heal_unchanged);
            // 1.50 at scale 2 reaches the original with that scale.
            assert_eq!(call(2, decimal(150, 2), 1), 2_000_000 + 15_000 + 20 - 1);
            hook.remove();
        }

        #[inline(never)]
        extern "C" fn scale_of(amount: Decimal) -> i64 {
            black_box(scale(amount) + 100)
        }

        #[test]
        fn a_detour_sees_a_decimals_value() {
            let vm = load(&format!(
                "{PRELUDE}fn main() -> _ {{ |amount: decimal::Decimal| \
                 if amount.to_float().unwrap() > 10.0 {{ Some(1) }} else {{ None }} }}"
            ));
            let hook =
                Applied::new(scale_of as *mut u8, callback_from_main(&vm), Mode::Detour).unwrap();
            let call: extern "C" fn(Decimal) -> i64 = black_box(scale_of);
            assert_eq!(call(decimal(125, 1)), 1);
            assert_eq!(call(decimal(95, 1)), 101);
            hook.remove();
        }
    }
}

mod declared_return;
