//! A hook whose callback takes the call, on native functions.

use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering};

use xur_vm::Vm;

use super::test_scripts::{load, run_main_text};

/// Runs a script that hooks `target`, a function of `signature`, with the
/// callback `detour` and applies the hook; gives the installation's error
/// text if it fails.
fn hook(target: usize, signature: &str, detour: &str) -> Result<Vm, String> {
    let create = match signature {
        "" => format!("hooking::create({target}, {detour})"),
        signature => format!("hooking::create_as::<{signature}>({target}, {detour})"),
    };
    let vm = load(&format!(
        r#"
use std::cell;
use std::fmt;
use std::stub::hooking;

fn main() -> str {{
    let kept = cell::new(None);
    match {create} {{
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

fn hooked(target: usize, signature: &str, detour: &str) -> Vm {
    hook(target, signature, detour).unwrap_or_else(|error| panic!("{error}"))
}

#[inline(never)]
extern "C" fn seven(a: i64, b: i64, c: i64, d: i64, e: i64, f: i64, g: i64) -> i64 {
    black_box(a + b + c + d + e + f + g * 10)
}

#[test]
fn the_call_gives_its_arguments_and_resumes_with_the_ones_replaced() {
    let _vm = hooked(
        seven as *const () as usize,
        "fn(i64, i64, i64, i64, i64, i64, i64) -> i64",
        "|call: hooking::Call| { \
             if call.arg(6) == 7 { call.set_arg(0, 100); call.set_arg(6, 70); \
                 if call.arg(0) != 100 { return Some(-1); } \
                 None } \
             else if call.arg(0) == 2 { Some(call.arg_count() * 1000 + call.arg(5)) } \
             else { None } }",
    );
    let call: extern "C" fn(i64, i64, i64, i64, i64, i64, i64) -> i64 = black_box(seven);
    // The first argument is in a register, the last on the stack: both
    // are replaced, and the original runs with them.
    assert_eq!(call(1, 2, 3, 4, 5, 6, 7), 100 + 2 + 3 + 4 + 5 + 6 + 700);
    assert_eq!(call(2, 0, 0, 0, 0, 6, 0), 7006);
    // `None` with nothing replaced is the call as it was made.
    assert_eq!(call(3, 0, 0, 0, 0, 0, 1), 13);
}

static ADDED: AtomicUsize = AtomicUsize::new(0);

#[inline(never)]
extern "C" fn add(a: i64, b: i64) -> i64 {
    ADDED.fetch_add(1, Ordering::Relaxed);
    black_box(a + b)
}

#[test]
fn the_callback_runs_the_original_and_it_is_not_run_again() {
    let _vm = hooked(
        add as *const () as usize,
        "fn(i64, i64) -> i64",
        "|call: hooking::Call| { \
             if call.arg(0) == 1 { Some(call.original_unchanged() * 10) } \
             else if call.arg(0) == 2 { Some(call.original(5, 5) + 1) } \
             else if call.arg(0) == 3 { call.original(7, 7); None } \
             else if call.arg(0) == 4 { call.set_arg(1, 40); Some(call.original_unchanged()) } \
             else if call.arg(0) == 5 { call.original(1); Some(-1) } \
             else if call.arg(0) == 6 { call.set_arg(0, 1.5); Some(-1) } \
             else { None } }",
    );
    let call: extern "C" fn(i64, i64) -> i64 = black_box(add);
    let runs = || ADDED.swap(0, Ordering::Relaxed);
    runs();
    assert_eq!(call(1, 2), 30);
    assert_eq!(runs(), 1);
    assert_eq!(call(2, 2), 11);
    assert_eq!(runs(), 1);
    // The callback ran the original and gave no result of its own: what
    // the original returned to it is the call's result.
    assert_eq!(call(3, 3), 14);
    assert_eq!(runs(), 1);
    // `original_unchanged` passes what the caller passed.
    assert_eq!(call(4, 4), 8);
    assert_eq!(runs(), 1);
    // A wrong number of arguments, and a value of another type, raise in
    // the callback: the call runs as it was made.
    assert_eq!(call(5, 1), 6);
    assert_eq!(call(6, 1), 7);
    assert_eq!(runs(), 2);
}

#[inline(never)]
extern "C" fn negated(a: i64) -> i64 {
    black_box(-a)
}

#[test]
fn an_argument_replaced_after_the_original_ran_is_an_error_that_says_so() {
    let vm = hooked(
        negated as *const () as usize,
        "fn(i64) -> i64",
        "|call: hooking::Call| { \
             if call.arg(0) == 1 { call.original_unchanged(); call.set_arg(0, 9); return Some(500); } \
             call.original(2); \
             std::thread::spawn(|| call.set_arg(0, 9)); \
             std::thread::sleep(300); \
             Some(call.arg(0)) }",
    );
    let (errors, raised) = std::sync::mpsc::channel();
    vm.set_unjoined_thread_errors(Box::new(move |error| {
        let _ = errors.send(error.to_owned());
    }));
    let call: extern "C" fn(i64) -> i64 = black_box(negated);
    // The callback fails: what the original returned is the call's result.
    assert_eq!(call(1), -1);
    // The argument is what it was.
    assert_eq!(call(3), 3);
    let error = raised
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    assert!(
        error.starts_with("`set_arg` after the original has run"),
        "{error}"
    );
}

#[inline(never)]
extern "C" fn scale(a: f64, b: f32, c: i32) -> f64 {
    black_box(a * f64::from(b) + f64::from(c))
}

#[test]
fn floats_are_arguments_and_results_of_the_call() {
    let _vm = hooked(
        scale as *const () as usize,
        "fn(f64, f32, i32) -> f64",
        "|call: hooking::Call| { \
             if call.arg(2) == 1 { Some(call.original(call.arg(0) * 2.0, 0.5, 10) + 0.25) } \
             else { call.set_arg(1, 3.0); None } }",
    );
    let call: extern "C" fn(f64, f32, i32) -> f64 = black_box(scale);
    assert_eq!(call(4.0, 100.0, 1), 4.0 + 10.0 + 0.25);
    assert_eq!(call(4.0, 100.0, 2), 14.0);
}

#[inline(never)]
extern "C" fn once(a: i64) -> i64 {
    black_box(a + 1)
}

#[test]
fn a_call_kept_past_its_hook_raises_and_its_arguments_stay_readable() {
    let _vm = hooked(
        once as *const () as usize,
        "fn(i64) -> i64",
        "|call: hooking::Call| { \
             if call.arg(0) == 1 { kept.set(Some(call)); return Some(if call.is_live() { 500 } else { 0 }); } \
             let old: hooking::Call = kept.get().unwrap(); \
             if old.is_live() { return Some(-1); } \
             if call.arg(0) == 2 { return Some(old.arg(0) + 1000); } \
             if call.arg(0) == 3 { old.set_arg(0, 9); return Some(-2); } \
             old.original_unchanged(); \
             Some(-3) }",
    );
    let call: extern "C" fn(i64) -> i64 = black_box(once);
    assert_eq!(call(1), 500);
    assert_eq!(call(2), 1001);
    // Used after its hook returned, the kept call raises: the callback
    // fails, and the call runs as it was made.
    assert_eq!(call(3), 4);
    assert_eq!(call(4), 5);
}

#[inline(never)]
extern "C" fn untouched(a: i64) -> i64 {
    black_box(a + 1)
}

#[test]
fn a_callback_that_takes_the_call_needs_the_functions_signature() {
    let error = hook(
        untouched as *const () as usize,
        "",
        "|call: hooking::Call| None",
    )
    .err()
    .expect("installed with no signature");
    assert!(error.contains("signature"), "{error}");
    assert_eq!(black_box(untouched as extern "C" fn(i64) -> i64)(1), 2);
}
