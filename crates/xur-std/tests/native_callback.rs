//! `std::native::Callback` from scripts: native code calling script functions.
#![cfg(target_os = "linux")]

mod common;

/// The program whose `main` runs `body` with libc open as `libc`, and four
/// 32-bit numbers to sort with `qsort`.
fn program(body: &str) -> String {
    format!(
        r#"use std::io;
use std::native;
use std::native::Type;

fn numbers() -> bytes {{
    let buffer = std::bytes::zeroed(16);
    for (index, value) in [30, 10, 40, 20].enumerate() {{
        buffer[index * 4] = value;
    }}
    buffer
}}

fn firsts(buffer: bytes) -> [u8] {{
    [buffer[0], buffer[4], buffer[8], buffer[12]]
}}

// Runs `callback` on a thread native code starts, where no script waits for it.
fn on_native_thread(callback: native::Callback) {{
    let libc = native::open("libc.so.6").unwrap();
    let create = libc.bind::<fn(bytes, *u8, *u8, *u8) -> i32>("pthread_create").unwrap();
    let join = libc.bind::<fn(u64, *u8) -> i32>("pthread_join").unwrap();
    let thread = std::bytes::zeroed(8);
    std::assert::is_eq(create.call(thread, 0, callback, 7), 0);
    let id = 0;
    for index in 0..8 {{
        let byte = thread[index] as i64;
        id = id + (byte << (index * 8));
    }}
    std::assert::is_eq(join.call(id, 0), 0);
}}

fn main() -> Result<()> {{
    let libc = native::open("libc.so.6")?;
    let qsort = libc.bind::<fn(bytes, usize, usize, *u8)>("qsort")?;
{body}
    Ok(())
}}"#
    )
}

fn run(body: &str) -> Result<String, String> {
    common::run_within(20, &program(body))
}

#[test]
fn qsort_sorts_with_a_script_comparison() {
    let printed = run(r#"    let buffer = numbers();
    let calls = [];
    let compare = native::callback::<fn(*u8, *u8) -> i32>(|a, b| {
        calls.push(1);
        native::read(Type::I32, a) - native::read(Type::I32, b)
    })?;
    qsort.call(buffer, 4, 4, compare);
    io::println("{} {}", firsts(buffer), calls.len() > 2);
    io::println("{}", compare.signature());"#)
    .unwrap();
    assert_eq!(printed, "[10, 20, 30, 40] true\nint32_t (void *, void *)\n");
}

#[test]
fn arguments_keep_their_declared_type_and_come_back_unchanged() {
    let printed = run(
        r#"    let show = |value| { io::println("{}", std::any::type_of(value)); value };
    let i8s = native::callback::<fn(i8) -> i8>(show)?;
    io::println("{}", native::bind_at::<fn(i8) -> i8>(i8s.address()).call(-128));
    let u16s = native::callback::<fn(u16) -> u16>(show)?;
    io::println("{}", native::bind_at::<fn(u16) -> u16>(u16s.address()).call(65535));
    let i32s = native::callback::<fn(i32) -> i32>(show)?;
    io::println("{}", native::bind_at::<fn(i32) -> i32>(i32s.address()).call(-7));
    let u64s = native::callback::<fn(u64) -> u64>(show)?;
    io::println("{}", native::bind_at::<fn(u64) -> u64>(u64s.address()).call(18446744073709551615));
    let sizes = native::callback::<fn(usize) -> usize>(show)?;
    io::println("{}", native::bind_at::<fn(usize) -> usize>(sizes.address()).call(9));
    let f32s = native::callback::<fn(f32) -> f32>(show)?;
    io::println("{}", native::bind_at::<fn(f32) -> f32>(f32s.address()).call(1.5));
    let f64s = native::callback::<fn(f64) -> f64>(show)?;
    io::println("{}", native::bind_at::<fn(f64) -> f64>(f64s.address()).call(-2.25));
    let bools = native::callback::<fn(bool) -> bool>(show)?;
    io::println("{}", native::bind_at::<fn(bool) -> bool>(bools.address()).call(true));"#,
    )
    .unwrap();
    assert_eq!(
        printed,
        "i8\n-128\nu16\n65535\ni32\n-7\nu64\n18446744073709551615\nusize\n9\nf32\n1.5\nf64\n-2.25\nbool\ntrue\n"
    );
}

#[test]
fn structs_pass_through_a_callback() {
    let printed = run(
        r#"    let pair = native::struct_type([Type::I32, Type::F64]).build();
    let signature = native::Signature::builder().arg(pair).ret(pair).build()?;
    let double = native::Callback::new(signature, |value| {
        native::struct_value(pair, [value.field(0) * 2, value.field(1) * 2.0])
    })?;
    let call = native::at(double.address()).signature(signature).build()?;
    let result = call.call(native::struct_value(pair, [4, 1.25]));
    io::println("{} {}", result.field(0), result.field(1));"#,
    )
    .unwrap();
    assert_eq!(printed, "8 2.5\n");
}

/// `run`, for a program that reports an error: what it printed, and its
/// standard error.
fn run_reporting(body: &str) -> (String, String) {
    let (printed, errors) = common::run_capturing(xur_std::registry(), &program(body));
    (printed.unwrap(), errors)
}

#[test]
fn an_error_in_a_callback_is_raised_by_the_call_that_ran_it() {
    let (printed, errors) = run_reporting(
        r#"    let buffer = numbers();
    let calls = [];
    let failing = native::callback::<fn(*u8, *u8) -> i32>(|a, b| {
        calls.push(1);
        std::panic("no order")
    })?;
    let compare = native::callback::<fn(*u8, *u8) -> i32>(|a, b| {
        native::read(Type::I32, a) - native::read(Type::I32, b)
    })?;
    on_native_thread(native::callback::<fn(*u8) -> *u8>(|_| {
        qsort.call(buffer, 4, 4, failing);
        io::println("not reached");
        0
    })?);
    // The comparison was not run again after it failed.
    io::println("{}", calls.len());
    // The next call starts clean.
    qsort.call(buffer, 4, 4, compare);
    io::println("{}", firsts(buffer));"#,
    );
    assert_eq!(printed, "1\n[10, 20, 30, 40]\n");
    assert!(errors.contains("no order (at main.xur:"), "{errors}");
    assert_eq!(errors.matches("no order").count(), 1, "{errors}");
}

#[test]
fn a_callback_can_use_question_mark() {
    let half = r#"    let half = native::callback::<fn(i32) -> i32>(|number| -> Result<i32> {
        if number % 2 == 1 { Err("odd")?; }
        Ok(number / 2)
    })?;
    let half = native::bind_at::<fn(i32) -> i32>(half.address());"#;
    let printed = run(&format!("{half}\n    io::println(\"{{}}\", half.call(8));")).unwrap();
    assert_eq!(printed, "4\n");
    let error = run(&format!("{half}\n    half.call(7);")).unwrap_err();
    assert_eq!(error, "odd");
    // Also where native code takes no result.
    let error = run(
        r#"    let nothing = native::callback::<fn(i32)>(|_| Err("lost?"))?;
    native::bind_at::<fn(i32)>(nothing.address()).call(1);"#,
    )
    .unwrap_err();
    assert_eq!(error, "lost?");
}

#[test]
fn a_result_of_the_wrong_type_is_an_error() {
    let error = run(
        r#"    let text = native::callback::<fn(i32) -> i32>(|_| "text")?;
    native::bind_at::<fn(i32) -> i32>(text.address()).call(1);"#,
    )
    .unwrap_err();
    assert_eq!(
        error,
        "the callback returned a string, which is not a native `int32_t`"
    );
    let error = run(
        r#"    let wide = native::callback::<fn(i32) -> i8>(|_| 300)?;
    native::bind_at::<fn(i32) -> i8>(wide.address()).call(1);"#,
    )
    .unwrap_err();
    assert_eq!(
        error,
        "the callback returned 300, which is not a native `int8_t`"
    );
}

#[test]
fn a_nested_call_keeps_its_own_error() {
    // A clean call inside a callback, then one that fails: the error goes
    // through both calls.
    let error = run(r#"    let abs = libc.bind::<fn(i32) -> i32>("abs")?;
    let inner = native::callback::<fn(i32) -> i32>(|number| {
        if number == 0 { std::panic("inner"); }
        abs.call(number)
    })?;
    let inner = native::bind_at::<fn(i32) -> i32>(inner.address());
    let outer = native::callback::<fn(i32) -> i32>(|number| inner.call(number) + 1)?;
    let outer = native::bind_at::<fn(i32) -> i32>(outer.address());
    std::assert::is_eq(outer.call(-5), 6);
    outer.call(0);"#)
    .unwrap_err();
    assert!(error.contains("inner"), "{error}");
}

#[test]
fn a_native_thread_runs_a_callback_and_its_error_is_reported() {
    let (printed, errors) = run_reporting(
        r#"    let seen = [];
    on_native_thread(native::callback::<fn(u64) -> *u8>(|argument| { seen.push(argument); 0 })?);
    io::println("{}", seen);
    on_native_thread(native::callback::<fn(u64) -> *u8>(|_| std::panic("alone"))?);"#,
    );
    assert_eq!(printed, "[7]\n");
    assert!(
        errors.starts_with("error in a callback: alone (at main.xur:"),
        "{errors}"
    );
}

#[test]
fn a_leaked_pointer_outlives_its_callback() {
    let printed = run(r#"    let leak = || -> Result<u64> {
        let double = native::callback::<fn(i32) -> i32>(|number| number * 2)?;
        Ok(double.leak())
    };
    let address = leak()?;
    // Others made since would take freed code's place.
    let others = [1, 2, 3, 4, 5].map(|_| native::callback::<fn(i32) -> i32>(|_| 0));
    io::println("{}", native::bind_at::<fn(i32) -> i32>(address).call(21));"#)
    .unwrap();
    assert_eq!(printed, "42\n");
}

#[test]
fn a_signature_a_callback_cannot_have_is_refused() {
    let printed = run(r#"    let text = native::callback::<fn(str)>(|_| ());
    match text { Ok(_) => {} Err(message) => io::println("{}", message) }
    let variadic = native::Signature::builder().arg(Type::I32).variadic().build()?;
    io::println("{}", native::Callback::new(variadic, |_| ()).is_err());"#)
    .unwrap();
    assert_eq!(
        printed,
        "native code passes a callback a pointer, not a `str`: declare it `*u8`\ntrue\n"
    );
}
