//! Calls between compiled functions: what a caller and its callee agree on,
//! and what every call does before the callee's body runs.

use super::*;

// ---- caller and callee agree on how the result is passed ------------------

differential!(
    a_generic_callee_returning_a_number_hands_it_back,
    ["f"],
    "5 a\n",
    r#"
    fn pick<T>(x: T) { 5 }
    #[jit(always)]
    fn f(s: str) -> str { let v = pick(s); std::fmt::format("{} {}", v, s) }
    fn main() { std::io::println("{}", f("a")); }"#
);

differential!(
    mutually_recursive_functions_without_return_types,
    ["a"],
    "7 7\n",
    r#"
    #[jit(always)]
    fn a(n: i64) { if n > 0 { b(n - 1); } 7 }
    fn b(n: i64) { a(n) }
    fn main() { std::io::println("{} {}", a(3), b(2)); }"#
);

differential!(
    mutually_recursive_functions_using_each_others_result,
    ["depth"],
    "true false 4\n",
    r#"
    #[jit(always)]
    fn even(n: i64) { if n == 0 { true } else { odd(n - 1) } }
    fn odd(n: i64) { if n == 0 { false } else { even(n - 1) } }
    #[jit(always)]
    fn depth(n: i64) { if n == 0 { 0 } else { 1 + other(n - 1) } }
    fn other(n: i64) { depth(n) }
    fn main() { std::io::println("{} {} {}", even(10), even(7), depth(4)); }"#
);

differential!(
    a_number_passed_for_a_type_parameter_is_a_whole_value,
    ["f"],
    "8 8\n",
    r#"
    fn show<T>(x: T) -> str { std::fmt::format("{}", x) }
    #[jit(always)]
    fn f(n: i64) -> str { let m = n + 1; show(m) + " " + show(8) }
    fn main() { std::io::println("{}", f(7)); }"#
);

differential!(
    a_call_with_the_wrong_number_of_arguments_raises,
    ["f"],
    "",
    r#"
    fn two(a: i64, b: i64) -> i64 { a + b }
    #[jit(always)]
    fn f(n: i64) -> i64 { let g = two; n + g(n) }
    fn main() { std::io::println("{}", f(7)); }"#
);

// ---- decorators -----------------------------------------------------------

differential!(
    a_direct_call_of_a_decorated_function_runs_its_decorator,
    ["f"],
    "41 41\n",
    r#"
    fn plus_one(g: fn(i64) -> i64) -> fn(i64) -> i64 { |x| g(x) + 1 }
    #[decorate(plus_one)]
    fn base(x: i64) -> i64 { x * 10 }
    #[jit(always)]
    fn f(x: i64) -> i64 { base(x) }
    fn main() { std::io::println("{} {}", f(4), base(4)); }"#
);

differential!(
    a_decorated_function_calling_itself_runs_its_decorator,
    ["count"],
    "5\n",
    r#"
    fn plus_one(g: fn(i64) -> i64) -> fn(i64) -> i64 { |x| g(x) + 1 }
    #[decorate(plus_one)]
    #[jit(always)]
    fn count(n: i64) -> i64 { if n == 0 { 0 } else { count(n - 1) + 1 } }
    fn main() { std::io::println("{}", count(2)); }"#
);

// ---- what a call checks before the body runs ------------------------------

differential!(
    a_generic_call_makes_its_arguments_the_first_ones_type,
    ["same"],
    "P { x: 1 } P { x: 2 }\n",
    r#"
    struct P { x: i64 }
    struct Q { x: i64, y: i64 }
    #[jit(always)]
    fn same<T>(a: T, b: T) -> str { std::fmt::format("{} {}", a, b) }
    fn main() { std::io::println("{}", same(P { x: 1 }, Q { x: 2, y: 3 })); }"#
);

differential!(
    a_generic_call_turns_a_record_into_the_struct,
    ["same"],
    "P { x: 1 } P { x: 2 }\n",
    r#"
    struct P { x: i64 }
    #[jit(always)]
    fn same<T>(a: T, b: T) -> str { std::fmt::format("{} {}", a, b) }
    fn main() { std::io::println("{}", same(P { x: 1 }, @{ x: 2 })); }"#
);

differential!(
    a_generic_call_from_compiled_code_checks_its_arguments,
    ["f"],
    "P { x: 1 } P { x: 2 }\n",
    r#"
    struct P { x: i64 }
    struct Q { x: i64, y: i64 }
    fn same<T>(a: T, b: T) -> str { std::fmt::format("{} {}", a, b) }
    #[jit(always)]
    fn f(p: P, q: Q) -> str { same(p, q) }
    fn main() { std::io::println("{}", f(P { x: 1 }, Q { x: 2, y: 3 })); }"#
);

differential!(
    a_closure_built_in_a_generic_function_keeps_its_type_arguments,
    [],
    "made\n",
    r#"
    struct P { x: i64 }
    impl P { fn make() -> str { "made" } }
    #[jit(always)]
    fn builder<T>(seed: T) -> fn() -> str { || T::make() }
    fn main() { let build = builder(P { x: 1 }); std::io::println("{}", build()); }"#
);

#[test]
fn a_direct_call_into_another_module_imports_relative_to_it() {
    let files = [
        (
            "main.xur",
            r#"use ::plugins::first::lib;
            #[jit(always)]
            fn f() -> i64 { lib::load() }
            fn main() { std::io::println("{}", f()); }"#,
        ),
        (
            "plugins/first/lib.xur",
            r#"pub fn load() -> i64 {
                let name = "helper.xur";
                std::import(name).value()
            }"#,
        ),
        ("plugins/first/helper.xur", "pub fn value() -> i64 { 7 }"),
    ];
    let printed = same_compiled_and_interpreted_files(&files, &["f"]);
    assert_eq!(printed, "7\n");
}

// ---- where an error points -------------------------------------------------

differential!(
    a_wrong_argument_points_at_the_parameter,
    ["f"],
    "",
    r#"
    #[jit(always)]
    fn f(s: str) -> i64 { 1 }
    fn main() { let g = f; std::io::println("{}", g(5)); }"#
);

differential!(
    a_wrong_argument_of_a_direct_call_points_at_the_parameter,
    ["f"],
    "",
    r#"
    fn h(s: str) -> i64 { 1 }
    #[jit(always)]
    fn f(x: _) -> i64 { h(x) }
    fn main() { std::io::println("{}", f(5)); }"#
);

differential!(
    an_error_in_a_callee_points_into_the_callee,
    ["f"],
    "",
    r#"
    fn divide(a: i64, b: i64) -> i64 { a / b }
    #[jit(always)]
    fn f(a: i64) -> i64 {
        let zero = a - a;
        divide(a, zero)
    }
    fn main() { std::io::println("{}", f(5)); }"#
);

differential!(
    a_failed_match_points_at_the_match,
    ["f"],
    "",
    r#"
    #[jit(always)]
    fn f(xs: [i64]) -> i64 {
        let [a, b] = xs;
        a + b
    }
    fn main() { std::io::println("{}", f([1, 2, 3])); }"#
);

// ---- a panic in a native function ------------------------------------------

/// Runs `src`, whose `main` calls the native `host::fail`, which panics;
/// returns the panic's message and whether `f` was compiled.
fn panic_of(src: &str) -> (String, bool) {
    let registry = xur_std::registry();
    registry.module("host").function("fail", |n: i64| -> i64 {
        panic!("the host failed on {n}");
    });
    let registry = Arc::new(registry);
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:?}");
    let vm = Vm::new(program, registry, Box::new(Output::default()));
    let compiled = Arc::new(Mutex::new(false));
    let seen = Arc::clone(&compiled);
    vm.set_jit_events(Box::new(move |event: &xur_jit::JitEvent| {
        if event.name == "f" && matches!(event.outcome, xur_jit::JitOutcome::Compiled) {
            *seen.lock().unwrap() = true;
        }
    }));
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| vm.run_main()))
        .expect_err("the native function's panic reaches the embedder");
    let message = panic
        .downcast_ref::<String>()
        .cloned()
        .unwrap_or_else(|| "a panic that is not a formatted message".to_owned());
    let compiled = *compiled.lock().unwrap();
    (message, compiled)
}

#[test]
fn a_panic_in_a_native_function_unwinds_through_compiled_code() {
    let src = r#"
    #[jit(always)]
    fn f(n: i64) -> i64 {
        let label = "kept until the call returns";
        let got = host::fail(n);
        std::io::println("{}", label);
        got
    }
    fn main() { f(7); }"#;
    let (compiled_message, compiled) = panic_of(src);
    assert!(compiled, "`f` should compile");
    let interpreted_src = format!("#![disable_jit]{}", src.replace("#[jit(always)]", ""));
    let (interpreted_message, _) = panic_of(&interpreted_src);
    assert_eq!(compiled_message, "the host failed on 7");
    assert_eq!(compiled_message, interpreted_message);
}

// ---- a function called from the host gets hot ------------------------------

#[test]
fn a_function_the_host_calls_often_is_compiled() {
    if std::env::var("XUR_JIT").as_deref() == Ok("off") {
        return;
    }
    let src = "fn step(n: i64) -> i64 { n + 1 }\nfn main() {}";
    let registry = Arc::new(xur_std::registry());
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:?}");
    let vm = Vm::new(program, registry, Box::new(Output::default()));
    let compiled = Arc::new(Mutex::new(false));
    let seen = Arc::clone(&compiled);
    vm.set_jit_events(Box::new(move |event: &xur_jit::JitEvent| {
        if event.name == "step" && matches!(event.outcome, xur_jit::JitOutcome::Compiled) {
            *seen.lock().unwrap() = true;
        }
    }));
    // Each call from the host runs in an interpreter of its own.
    for n in 0..300 {
        let result = vm
            .call_fn("step", vec![xur_runtime::Value::int(n)])
            .expect("`step` exists");
        assert!(matches!(result, Ok(xur_runtime::Value::Int(_))));
    }
    assert!(*compiled.lock().unwrap(), "`step` should get hot");
}
