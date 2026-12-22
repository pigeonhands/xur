//! Differential tests for the JIT: each program runs twice, once with its
//! `#[jit(always)]` functions (and any hot closure) compiled and once with
//! nothing compiled (`#![disable_jit]`), and must print the same output and
//! raise the same error.
//!
//! Each case also names the functions that must compile, so a silent fallback
//! to the interpreter can't make a case pass without testing the JIT.

use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

use xur_resolve::Program;
use xur_span::MemoryFileLoader;

use crate::{JitEvent, JitOutcome, Vm};

#[derive(Clone, Default)]
struct Output(Arc<Mutex<Vec<u8>>>);

impl Write for Output {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// What one run of a program did: its printed output, its error (if `main`
/// raised), and the JIT's decisions as `name compiled` / `name fallback: why`.
struct RunOutcome {
    printed: String,
    error: Option<String>,
    events: Vec<String>,
}

/// Runs `src` on a thread with a large stack: the interpreter recurses on the
/// host stack, and a deep-recursion case must reach its own depth limit.
fn run_program(src: &str) -> RunOutcome {
    let src = src.to_owned();
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || run_program_here(&src))
        .unwrap()
        .join()
        .unwrap()
}

fn run_program_here(src: &str) -> RunOutcome {
    let registry = Arc::new(xur_std::registry());
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:?}\n{src}");
    let output = Output::default();
    let vm = Vm::new(program, registry, Box::new(output.clone()));
    let events: Arc<Mutex<Vec<String>>> = Arc::default();
    let collected = Arc::clone(&events);
    vm.set_jit_events(Box::new(move |event: &JitEvent| {
        let tag = match &event.outcome {
            JitOutcome::Compiled => "compiled".to_owned(),
            JitOutcome::Fallback { reason } => format!("fallback: {reason}"),
        };
        collected
            .lock()
            .unwrap()
            .push(format!("{} {tag}", event.name));
    }));
    let error = vm.run_main().err().map(|e| e.into_message());
    let printed = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();
    let events = events.lock().unwrap().clone();
    RunOutcome {
        printed,
        error,
        events,
    }
}

/// Runs `src` compiled and interpreted, asserts both behave the same and that
/// every function in `must_compile` was compiled; returns the printed output.
fn same_compiled_and_interpreted(src: &str, must_compile: &[&str]) -> String {
    let compiled = run_program(src);
    // `#![disable_jit]` also stops hot closures and functions compiling.
    let interpreted = run_program(&format!(
        "#![disable_jit]\n{}",
        src.replace("#[jit(always)]", "#[jit(never)]")
    ));
    assert!(
        interpreted.events.is_empty(),
        "the interpreted run compiled something: {:?}",
        interpreted.events
    );
    for name in must_compile {
        assert!(
            compiled
                .events
                .iter()
                .any(|e| e == &format!("{name} compiled")),
            "`{name}` should compile; events: {:?}",
            compiled.events
        );
    }
    assert_eq!(
        (&compiled.printed, &compiled.error),
        (&interpreted.printed, &interpreted.error),
        "compiled (left) and interpreted (right) runs differ; events: {:?}",
        compiled.events
    );
    compiled.printed
}

/// Declares a differential test: the program, the functions that must compile,
/// and the output both runs must print.
macro_rules! differential {
    ($name:ident, [$($compiled:literal),* $(,)?], $expected:expr, $src:expr $(,)?) => {
        #[test]
        fn $name() {
            let printed = same_compiled_and_interpreted($src, &[$($compiled),*]);
            assert_eq!(printed, $expected);
        }
    };
}

// ---- integer arithmetic ---------------------------------------------------

differential!(
    signed_division_and_remainder_round_toward_zero,
    ["f"],
    "-3 -1 3 1 -3 1\n",
    r#"
    #[jit(always)]
    fn f(a: i64, b: i64) -> str { std::fmt::format("{} {}", a / b, a % b) }
    fn main() {
        std::io::println("{} {} {}", f(-7, 2), f(7, 2), f(7, -2));
    }"#
);

differential!(
    compound_assignments,
    ["f"],
    "4 15 4 2\n",
    r#"
    #[jit(always)]
    fn f(a: i64, xs: [i64]) -> i64 {
        let i = 0;
        a += 2; a -= 1; a *= 6; a /= 2; a %= 13; a <<= 3; a >>= 2;
        xs[i] += a;
        i += 1;
        xs[i] *= 3;
        a
    }
    fn main() {
        let xs = [0, 5];
        let a = f(4, xs);
        std::io::println("{} {} {} {}", xs[0], xs[1], a, xs.len());
    }"#
);

differential!(
    division_by_zero_raises,
    ["f"],
    "",
    r#"
    #[jit(always)]
    fn f(a: i64, b: i64) -> i64 { a / b }
    fn main() { std::io::println("{}", f(1, 0)); }"#
);

differential!(
    remainder_by_zero_raises,
    ["f"],
    "",
    r#"
    #[jit(always)]
    fn f(a: i64, b: i64) -> i64 { a % b }
    fn main() { std::io::println("{}", f(1, 0)); }"#
);

differential!(
    i64_min_divided_by_minus_one,
    ["f"],
    "-9223372036854775808\n",
    r#"
    #[jit(always)]
    fn f(a: i64, b: i64) -> i64 { a / b }
    fn main() { std::io::println("{}", f(-9223372036854775807 - 1, -1)); }"#
);

differential!(
    i64_add_overflow,
    ["f"],
    "-9223372036854775808\n",
    r#"
    #[jit(always)]
    fn f(a: i64) -> i64 { a + 1 }
    fn main() { std::io::println("{}", f(9223372036854775807)); }"#
);

differential!(
    i64_mul_overflow,
    ["f"],
    "0\n",
    r#"
    #[jit(always)]
    fn f(a: i64) -> i64 { a * a }
    fn main() { std::io::println("{}", f(4294967296)); }"#
);

differential!(
    narrow_signed_arithmetic,
    ["f"],
    "-56\n",
    r#"
    #[jit(always)]
    fn f(a: i8, b: i8) -> i8 { a + b }
    fn main() { std::io::println("{}", f(100 as i8, 100 as i8)); }"#
);

differential!(
    narrow_unsigned_arithmetic_in_range,
    ["f"],
    "250\n",
    r#"
    #[jit(always)]
    fn f(a: u8, b: u8) -> u8 { a + b }
    fn main() { std::io::println("{}", f(200 as u8, 50 as u8)); }"#
);

differential!(
    unsigned_subtraction_below_zero,
    ["f"],
    "4294967295\n",
    r#"
    #[jit(always)]
    fn f(a: u32, b: u32) -> u32 { a - b }
    fn main() { std::io::println("{}", f(1 as u32, 2 as u32)); }"#
);

differential!(
    u64_above_i64_max,
    ["f"],
    "18446744073709551615 true\n",
    r#"
    #[jit(always)]
    fn f(a: u64) -> str { std::fmt::format("{} {}", a, a > (1 as u64)) }
    fn main() { std::io::println("{}", f((0 as u64) - (1 as u64))); }"#
);

differential!(
    unsigned_division_and_comparison,
    ["f"],
    "2147483647 1 true\n",
    r#"
    #[jit(always)]
    fn f(a: u32, b: u32) -> str { std::fmt::format("{} {} {}", a / b, a % b, a > b) }
    fn main() { std::io::println("{}", f(4294967295 as u32, 2 as u32)); }"#
);

differential!(
    bitwise_and_shifts,
    ["f"],
    "8 14 6 -16 -1 -1\n",
    r#"
    #[jit(always)]
    fn f(a: i64, b: i64) -> str {
        std::fmt::format("{} {} {} {} {} {}", a & b, a | b, a ^ b, -1 << 4, -8 >> 3, -1 as u64 >> 2)
    }
    fn main() { std::io::println("{}", f(12, 10)); }"#
);

differential!(
    shift_by_large_amounts,
    ["f"],
    "-9223372036854775808 1\n",
    r#"
    #[jit(always)]
    fn f(a: i64, s: i64) -> i64 { a << s }
    fn main() { std::io::println("{} {}", f(1, 63), f(1, 64)); }"#
);

differential!(
    unary_negation_and_not,
    ["f"],
    "-5 false 5\n",
    r#"
    #[jit(always)]
    fn f(a: i64, b: bool) -> str { std::fmt::format("{} {} {}", -a, !b, -(-a)) }
    fn main() { std::io::println("{}", f(5, true)); }"#
);

differential!(
    negating_i64_min,
    ["f"],
    "-9223372036854775808\n",
    r#"
    #[jit(always)]
    fn f(a: i64) -> i64 { -a }
    fn main() { std::io::println("{}", f(-9223372036854775807 - 1)); }"#
);

differential!(
    negating_an_unsigned_value_gives_a_signed_one,
    ["f"],
    "-1 -1 false -200\n",
    r#"
    #[jit(always)]
    fn f(a: u64, b: u8) -> str {
        let n = -a;
        std::fmt::format("{} {} {} {}", n, n >> 2, n > 0, -(b as i64))
    }
    fn main() { std::io::println("{}", f(1 as u64, 200 as u8)); }"#
);

// ---- casts ----------------------------------------------------------------

differential!(
    integer_casts_between_widths,
    ["f"],
    "",
    r#"
    #[jit(always)]
    fn f(a: i64) -> str {
        std::fmt::format("{} {} {} {}", a as u8, a as i8, a as u16, a as i32)
    }
    fn main() { std::io::println("{}", f(300)); std::io::println("{}", f(-1)); }"#
);

differential!(
    integer_casts_in_range,
    ["f"],
    "100 100 100 100\n",
    r#"
    #[jit(always)]
    fn f(a: i64) -> str {
        std::fmt::format("{} {} {} {}", a as u8, a as i8, a as u16, a as i32)
    }
    fn main() { std::io::println("{}", f(100)); }"#
);

differential!(
    float_to_int_and_back,
    [],
    "",
    r#"
    #[jit(always)]
    fn f(x: f64) -> str { std::fmt::format("{} {}", x as i64, (x as i64) as f64) }
    fn main() {
        std::io::println("{}", f(3.9));
        std::io::println("{}", f(-3.9));
        std::io::println("{}", f(1000000000000000000000000000000.0));
    }"#
);

// ---- floats ---------------------------------------------------------------

differential!(
    float_arithmetic_and_comparison,
    ["f"],
    "4 -1 3.75 0.6 true false\n",
    r#"
    #[jit(always)]
    fn f(a: f64, b: f64) -> str {
        std::fmt::format("{} {} {} {} {} {}", a + b, a - b, a * b, a / b, a < b, a == b)
    }
    fn main() { std::io::println("{}", f(1.5, 2.5)); }"#
);

differential!(
    float_division_by_zero_and_nan,
    ["f"],
    "",
    r#"
    #[jit(always)]
    fn f(a: f64, b: f64) -> str {
        let n = (a - a) / (b - b);
        std::fmt::format("{} {} {} {} {}", a / (b - b), -a / (b - b), n == n, n != n, n < 1.0)
    }
    fn main() { std::io::println("{}", f(1.0, 2.0)); }"#
);

differential!(
    float_remainder,
    ["f"],
    "1.5 -1.5\n",
    r#"
    #[jit(always)]
    fn f(a: f64, b: f64) -> f64 { a % b }
    fn main() { std::io::println("{} {}", f(7.5, 2.0), f(-7.5, 2.0)); }"#
);

differential!(
    f32_arithmetic_rounds_to_f32,
    ["f"],
    "0.4\n",
    r#"
    #[jit(always)]
    fn f(a: f32, b: f32) -> f32 { a * b + a }
    fn main() { std::io::println("{}", f(0.1 as f32, 3.0 as f32)); }"#
);

// ---- booleans and control flow -------------------------------------------

differential!(
    short_circuit_skips_the_right_side,
    ["f"],
    "false true\n",
    r#"
    #[jit(always)]
    fn f(a: i64, b: i64) -> str {
        let x = b != 0 && a / b > 0;
        let y = b == 0 || a / b > 0;
        std::fmt::format("{} {}", x, y)
    }
    fn main() { std::io::println("{}", f(1, 0)); }"#
);

differential!(
    while_with_break_and_continue,
    ["f"],
    "25\n",
    r#"
    #[jit(always)]
    fn f(n: i64) -> i64 {
        let i = 0;
        let total = 0;
        while true {
            i = i + 1;
            if i > n { break; }
            if i % 2 == 0 { continue; }
            total = total + i;
        }
        total
    }
    fn main() { std::io::println("{}", f(9)); }"#
);

differential!(
    nested_range_loops,
    ["f"],
    "85 0 6\n",
    r#"
    #[jit(always)]
    fn f(n: i64) -> str {
        let a = 0;
        for i in 0..n { for j in 0..i { a = a + i * j; } }
        let b = 0;
        for i in n..0 { b = b + i; }
        let c = 0;
        for i in 1..=3 { c = c + i; }
        std::fmt::format("{} {} {}", a, b, c)
    }
    fn main() { std::io::println("{}", f(6)); }"#
);

differential!(
    early_return_from_inside_a_loop,
    ["f"],
    "7 -1\n",
    r#"
    #[jit(always)]
    fn f(target: i64) -> i64 {
        for i in 0..10 { if i * i > target { return i; } }
        -1
    }
    fn main() { std::io::println("{} {}", f(40), f(1000)); }"#
);

differential!(
    recursion,
    ["fib"],
    "6765\n",
    r#"
    #[jit(always)]
    fn fib(n: i64) -> i64 { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }
    fn main() { std::io::println("{}", fib(20)); }"#
);

differential!(
    mutual_recursion,
    ["is_even"],
    "true false\n",
    r#"
    #[jit(always)]
    fn is_even(n: i64) -> bool { if n == 0 { true } else { is_odd(n - 1) } }
    #[jit(always)]
    fn is_odd(n: i64) -> bool { if n == 0 { false } else { is_even(n - 1) } }
    fn main() { std::io::println("{} {}", is_even(10), is_even(7)); }"#
);

differential!(
    deep_recursion_raises_the_same_error,
    [],
    "",
    r#"
    #[jit(always)]
    fn down(n: i64) -> i64 { if n == 0 { 0 } else { 1 + down(n - 1) } }
    fn main() { std::io::println("{}", down(1000000)); }"#
);

// ---- unit -----------------------------------------------------------------

differential!(
    unit_values_compare_and_print,
    ["f"],
    "() true false\n",
    r#"
    fn nothing() {}
    #[jit(always)]
    fn f() -> str {
        let u = nothing();
        std::fmt::format("{} {} {}", u, u == (), u != ())
    }
    fn main() { std::io::println("{}", f()); }"#
);

differential!(
    unit_function_with_side_effects_runs_once,
    ["f"],
    "a\na\n2\n",
    r#"
    fn say() { std::io::println("a"); }
    #[jit(always)]
    fn f() -> i64 { say(); say(); 2 }
    fn main() { std::io::println("{}", f()); }"#
);

differential!(
    untyped_function_returning_a_float,
    ["f"],
    "2.5\n",
    r#"
    fn half() { 0.5 }
    #[jit(always)]
    fn f() -> f64 { half() + 2.0 }
    fn main() { std::io::println("{}", f()); }"#
);

differential!(
    untyped_function_returning_a_string,
    [],
    "hi!\n",
    r#"
    fn greet() { "hi" }
    #[jit(always)]
    fn f() -> str { greet() + "!" }
    fn main() { std::io::println("{}", f()); }"#
);

differential!(
    untyped_function_with_mixed_returns,
    [],
    "1\n()\n",
    r#"
    fn pick(x: i64) { if x > 0 { return 1; } }
    #[jit(always)]
    fn f(x: i64) -> str { std::fmt::format("{}", pick(x)) }
    fn main() { std::io::println("{}", f(1)); std::io::println("{}", f(-1)); }"#
);

// ---- strings --------------------------------------------------------------

differential!(
    string_building_and_comparison,
    ["f"],
    "ab-ab true false 5\n",
    r#"
    #[jit(always)]
    fn f(a: str, b: str) -> str {
        let s = a + b + "-" + a + b;
        std::fmt::format("{} {} {} {}", s, a < b, a == b, s.len())
    }
    fn main() { std::io::println("{}", f("a", "b")); }"#
);

differential!(
    string_match,
    ["f"],
    "1 2 0\n",
    r#"
    #[jit(always)]
    fn f(s: str) -> i64 { match s { "one" => 1, "two" => 2, _ => 0 } }
    fn main() { std::io::println("{} {} {}", f("one"), f("two"), f("zz")); }"#
);

// ---- lists ----------------------------------------------------------------

differential!(
    list_indexing_and_mutation,
    [],
    "[1, 20, 3] 24 3\n",
    r#"
    #[jit(always)]
    fn f(n: i64) -> str {
        let xs = [1, 2, 3];
        xs[1] = xs[1] * 10;
        let total = 0;
        for x in xs { total = total + x; }
        std::fmt::format("{} {} {}", xs, total, xs.len())
    }
    fn main() { std::io::println("{}", f(0)); }"#
);

differential!(
    list_index_out_of_bounds,
    ["f"],
    "",
    r#"
    #[jit(always)]
    fn f(i: i64) -> i64 { let xs = [1, 2, 3]; xs[i] }
    fn main() { std::io::println("{}", f(3)); }"#
);

differential!(
    list_negative_index,
    ["f"],
    "",
    r#"
    #[jit(always)]
    fn f(i: i64) -> i64 { let xs = [1, 2, 3]; xs[i] }
    fn main() { std::io::println("{}", f(-1)); }"#
);

differential!(
    list_slices,
    ["f"],
    "[2, 3]\n",
    r#"
    #[jit(always)]
    fn f(a: i64, b: i64) -> str { let xs = [1, 2, 3, 4, 5]; std::fmt::format("{}", xs[a..b]) }
    fn main() {
        std::io::println("{}", f(1, 3));
        std::io::println("{}", f(3, 1));
    }"#
);

differential!(
    list_aliasing_after_copy,
    ["f"],
    "[9, 2] [9, 2]\n",
    r#"
    #[jit(always)]
    fn f() -> str {
        let a = [1, 2];
        let b = a;
        a[0] = 9;
        std::fmt::format("{} {}", a, b)
    }
    fn main() { std::io::println("{}", f()); }"#
);

// ---- structs, enums, tuples ----------------------------------------------

differential!(
    struct_params_are_by_value,
    ["bump"],
    "2 1\n",
    r#"
    struct P { x: i64 }
    #[jit(always)]
    fn bump(p: P) -> i64 { let q = p; q.x = q.x + 1; q.x }
    fn main() {
        let p = P { x: 1 };
        let r = bump(p);
        std::io::println("{} {}", r, p.x);
    }"#
);

differential!(
    struct_field_mutation_through_mut_param_copy,
    ["f"],
    "2 7\n",
    r#"
    struct P { x: i64, y: i64 }
    #[jit(always)]
    fn f(p: P) -> P { p.x = p.y; p.y = 7; p }
    fn main() { let q = f(P { x: 1, y: 2 }); std::io::println("{} {}", q.x, q.y); }"#
);

differential!(
    enum_match_with_guards_and_bindings,
    ["area"],
    "12 3 0 -1\n",
    r#"
    enum Shape { Rect(i64, i64), Square(i64), Empty }
    #[jit(always)]
    fn area(s: Shape) -> i64 {
        match s {
            Shape::Rect(w, h) => if w < 0 || h < 0 { -1 } else { w * h },
            Shape::Square(n) => n,
            Shape::Empty => 0,
        }
    }
    fn main() {
        std::io::println("{} {} {} {}",
            area(Shape::Rect(3, 4)), area(Shape::Square(3)), area(Shape::Empty), area(Shape::Rect(-1, 2)));
    }"#
);

differential!(
    nested_option_match,
    ["f"],
    "3 -1 -2\n",
    r#"
    #[jit(always)]
    fn f(o: Option<Option<i64>>) -> i64 {
        match o { Some(Some(n)) => n, Some(None) => -1, None => -2 }
    }
    fn main() { std::io::println("{} {} {}", f(Some(Some(3))), f(Some(None)), f(None)); }"#
);

differential!(
    tuples_build_and_destructure,
    ["f"],
    "3 1\n",
    r#"
    #[jit(always)]
    fn f(a: i64, b: i64) -> (i64, i64) { let t = (a, b); let (x, y) = t; (y, x) }
    fn main() { let (p, q) = f(1, 3); std::io::println("{} {}", p, q); }"#
);

differential!(
    match_with_early_return_arms,
    ["f"],
    "3 -1 -2\n",
    r#"
    struct K { x: i64 }
    #[jit(always)]
    fn f(a: Option<K>, b: Option<K>) -> i64 {
        let x = match a { Some(k) => k, None => return -1 };
        let y = match b { Some(k) => k, None => return -2 };
        x.x + y.x
    }
    fn main() {
        std::io::println("{} {} {}",
            f(Some(K { x: 1 }), Some(K { x: 2 })), f(None, Some(K { x: 2 })), f(Some(K { x: 1 }), None));
    }"#
);

differential!(
    non_exhaustive_match_raises,
    [],
    "10\n",
    r#"
    #[jit(always)]
    fn f(x: i64) -> i64 { match x { 1 => 10, 2 => 20 } }
    fn main() { std::io::println("{}", f(1)); std::io::println("{}", f(3)); }"#
);

// ---- Result and ? ---------------------------------------------------------

differential!(
    question_mark_propagates,
    [],
    "Ok(6)\nErr(\"negative\")\nErr(\"negative\")\n",
    r#"
    fn parse(x: i64) -> Result<i64, str> { if x < 0 { Err("negative") } else { Ok(x * 2) } }
    #[jit(always)]
    fn f(a: i64, b: i64) -> Result<i64, str> { let x = parse(a)?; let y = parse(b)?; Ok(x + y) }
    fn main() {
        std::io::println("{}", f(1, 2));
        std::io::println("{}", f(-1, 2));
        std::io::println("{}", f(1, -2));
    }"#
);

differential!(
    unwrap_on_none_raises,
    ["f"],
    "2\n",
    r#"
    #[jit(always)]
    fn f(o: Option<i64>) -> i64 { o.unwrap() + 1 }
    fn main() { std::io::println("{}", f(Some(1))); std::io::println("{}", f(None)); }"#
);

// ---- closures, generics, methods -----------------------------------------

differential!(
    closures_capture_by_value,
    ["f"],
    "6 100\n",
    r#"
    #[jit(always)]
    fn f(n: i64) -> str {
        let k = n;
        let add = |x: i64| x + k;
        k = 100;
        std::fmt::format("{} {}", add(1), k)
    }
    fn main() { std::io::println("{}", f(5)); }"#
);

differential!(
    generic_identity_over_many_types,
    ["id"],
    "1 2.5 s true [1, 2]\n",
    r#"
    #[jit(always)]
    fn id<T>(x: T) -> T { x }
    fn main() {
        std::io::println("{} {} {} {} {}", id(1), id(2.5), id("s"), id(true), id([1, 2]));
    }"#
);

differential!(
    methods_on_self_and_chaining,
    ["Counter::add", "Counter::total"],
    "6\n",
    r#"
    struct Counter { n: i64 }
    impl Counter {
        #[jit(always)]
        fn add(self, k: i64) -> Counter { Counter { n: self.n + k } }
        #[jit(always)]
        fn total(self) -> i64 { self.n }
    }
    fn main() { std::io::println("{}", Counter { n: 1 }.add(2).add(3).total()); }"#
);

differential!(
    constants_inside_compiled_code,
    ["f"],
    "x12\n",
    r#"
    const SCALE: i64 = 3;
    const NAME: str = "x";
    #[jit(always)]
    fn f(n: i64) -> str { std::fmt::format("{}{}", NAME, n * SCALE) }
    fn main() { std::io::println("{}", f(4)); }"#
);

// ---- hot paths: the adaptive JIT compiling mid-run -------------------------

differential!(
    compiled_callee_in_a_hot_loop,
    ["drive", "step"],
    "234408\n",
    r#"
    #[jit(always)]
    fn step(acc: i64, i: i64) -> i64 { (acc * 31 + i) % 1000003 }
    #[jit(always)]
    fn drive(n: i64) -> i64 { let a = 7; for i in 0..n { a = step(a, i); } a }
    fn main() { std::io::println("{}", drive(5000)); }"#
);

// ---- field and element reads typed by their declarations -----------------

differential!(
    narrow_field_arithmetic_wraps_at_its_width,
    ["f"],
    "-56 4294967295 44\n",
    r#"
    struct W { a: i8, b: u32, c: u8 }
    #[jit(always)]
    fn f(w: W) -> str { std::fmt::format("{} {} {}", w.a + w.a, w.b - (1 as u32), w.c * (2 as u8)) }
    fn main() { std::io::println("{}", f(W { a: 100 as i8, b: 0 as u32, c: 150 as u8 })); }"#
);

differential!(
    float_fields_in_arithmetic,
    [],
    "3.5 0.30000000000000004\n",
    r#"
    struct V { x: f64, y: f32 }
    #[jit(always)]
    fn f(v: V) -> str { std::fmt::format("{} {}", v.x * 2.0 + 1.0, v.y * (3.0 as f32)) }
    fn main() { std::io::println("{}", f(V { x: 1.25, y: 0.1 as f32 })); }"#
);

differential!(
    nested_struct_fields,
    ["f"],
    "42\n",
    r#"
    struct Inner { n: i64 }
    struct Outer { inner: Inner, k: i64 }
    #[jit(always)]
    fn f(o: Outer) -> i64 { o.inner.n * 10 + o.k }
    fn main() { std::io::println("{}", f(Outer { inner: Inner { n: 4 }, k: 2 })); }"#
);

differential!(
    bool_field_in_a_condition,
    ["f"],
    "4 0\n",
    r#"
    struct Flags { on: bool, n: i64 }
    #[jit(always)]
    fn f(x: Flags) -> i64 { if x.on && x.n > 1 { x.n - 1 } else { 0 } }
    fn main() { std::io::println("{} {}", f(Flags { on: true, n: 5 }), f(Flags { on: false, n: 5 })); }"#
);

differential!(
    typed_list_param_elements,
    ["f"],
    "5\n-294967295\n",
    r#"
    #[jit(always)]
    fn f(xs: [i32], i: i64) -> i32 { xs[i] * (2 as i32) + xs[0] }
    fn main() {
        std::io::println("{}", f([1, 2, 2000000000] as [i32], 1));
        std::io::println("{}", f([1, 2, 2000000000] as [i32], 2));
    }"#
);

differential!(
    field_read_after_assignment,
    ["f"],
    "12\n",
    r#"
    struct P { x: i64, y: i64 }
    #[jit(always)]
    fn f(p: P) -> i64 { let q = p; q.x = q.y + 1; q.y = q.x * 2; q.x + q.y }
    fn main() { std::io::println("{}", f(P { x: 0, y: 3 })); }"#
);

differential!(
    fields_of_different_types_in_one_function,
    ["f"],
    "2 2.5 0 x!\n",
    r#"
    struct M { a: i64, b: f64, c: u8, s: str }
    #[jit(always)]
    fn f(m: M) -> str {
        std::fmt::format("{} {} {} {}", m.a + 1, m.b + 1.0, m.c + (1 as u8), m.s + "!")
    }
    fn main() { std::io::println("{}", f(M { a: 1, b: 1.5, c: 255 as u8, s: "x" })); }"#
);

differential!(
    generic_struct_field_is_not_guessed,
    [],
    "2\n",
    r#"
    struct Holder<T> { v: T }
    #[jit(always)]
    fn f(h: Holder<i64>) -> i64 { h.v + 1 }
    fn main() { std::io::println("{}", f(Holder { v: 1 })); }"#
);

differential!(
    method_on_self_field_arithmetic,
    ["Acc::add"],
    "22\n",
    r#"
    struct Acc { total: i64, step: i64 }
    impl Acc {
        #[jit(always)]
        fn add(self, times: i64) -> i64 { self.total + self.step * times }
    }
    fn main() { std::io::println("{}", Acc { total: 10, step: 3 }.add(4)); }"#
);

// ---- parameter checks where values enter compiled code ------------------

differential!(
    a_wrong_struct_through_a_function_value_raises,
    ["get_a"],
    "7\n",
    r#"
    struct A { x: i64 }
    struct B { x: i64 }
    #[jit(always)]
    fn get_a(a: A) -> i64 { a.x }
    fn main() {
        let f = get_a;
        std::io::println("{}", f(A { x: 7 }));
        std::io::println("{}", f(B { x: 7 }));
    }"#
);

differential!(
    an_out_of_range_int_param_from_the_interpreter_raises,
    ["small"],
    "200\n",
    r#"
    #[jit(always)]
    fn small(n: u8) -> u8 { n }
    fn main() {
        let ok = 200;
        std::io::println("{}", small(ok));
        let big = 300;
        std::io::println("{}", small(big));
    }"#
);

differential!(
    an_out_of_range_literal_to_a_compiled_callee_raises,
    ["small"],
    "",
    r#"
    #[jit(always)]
    fn small(n: u8) -> u8 { n }
    #[jit(always)]
    fn caller() -> u8 { small(300) }
    fn main() { std::io::println("{}", caller()); }"#
);

differential!(
    a_record_param_is_coerced_to_the_struct,
    ["show"],
    "P { x: 5 } 5\n",
    r#"
    struct P { x: i64 }
    #[jit(always)]
    fn show(p: P) -> str { std::fmt::format("{} {}", p, p.x) }
    fn main() { std::io::println("{}", show(@{ x: 5 })); }"#
);

differential!(
    a_record_passed_by_a_compiled_caller_is_coerced,
    ["caller", "show"],
    "P { x: 5 }\n6\n",
    r#"
    struct P { x: i64 }
    #[jit(always)]
    fn show(p: P) -> i64 { std::io::println("{}", p); p.x + 1 }
    #[jit(always)]
    fn caller(r: record) -> i64 { show(r) }
    fn main() { std::io::println("{}", caller(@{ x: 5 })); }"#
);

differential!(
    a_wrongly_typed_list_from_a_compiled_caller_raises,
    ["caller", "count"],
    "1\n",
    r#"
    #[jit(always)]
    fn count(xs: [str]) -> i64 { xs.len() }
    #[jit(always)]
    fn caller(v: _) -> i64 { count(v) }
    fn main() {
        std::io::println("{}", caller(["a"] as [str]));
        std::io::println("{}", caller([1] as [i64]));
    }"#
);

differential!(
    structs_pass_between_compiled_functions,
    ["Acc::total", "sum"],
    "15\n",
    r#"
    struct Acc { a: i64, b: i64 }
    impl Acc {
        #[jit(always)]
        fn total(self) -> i64 { self.a + self.b }
    }
    #[jit(always)]
    fn sum(x: Acc, y: Acc) -> i64 { x.total() + y.total() }
    fn main() { std::io::println("{}", sum(Acc { a: 1, b: 2 }, Acc { a: 3, b: 9 })); }"#
);

differential!(
    proven_arguments_pass_without_checks,
    ["outer", "count", "px"],
    "2 7\n",
    r#"
    struct P { x: i64 }
    struct Holder { p: P, names: [str] }
    #[jit(always)]
    fn count(xs: [str]) -> i64 { xs.len() }
    #[jit(always)]
    fn px(p: P) -> i64 { p.x }
    #[jit(always)]
    fn outer(h: Holder, names: [str]) -> str {
        // A parameter passed on and a field of the parameter's type: each is
        // already known to have the type.
        std::fmt::format("{} {}", count(names), px(h.p))
    }
    fn main() {
        let names = ["a", "b"] as [str];
        std::io::println("{}", outer(Holder { p: P { x: 7 }, names: names }, names));
    }"#
);

// ---- direct calls whose result is a heap value ----------------------------

differential!(
    a_compiled_callee_returning_a_string,
    ["caller", "greet"],
    "hi bob! hi ann!\n",
    r#"
    #[jit(always)]
    fn greet(name: str) -> str { "hi " + name + "!" }
    #[jit(always)]
    fn caller(a: str, b: str) -> str { greet(a) + " " + greet(b) }
    fn main() { std::io::println("{}", caller("bob", "ann")); }"#
);

differential!(
    a_compiled_callee_returning_a_struct,
    ["caller", "make"],
    "P { x: 3, y: 4 } 7\n",
    r#"
    struct P { x: i64, y: i64 }
    #[jit(always)]
    fn make(x: i64) -> P { P { x: x, y: x + 1 } }
    #[jit(always)]
    fn caller(x: i64) -> str { let p = make(x); std::fmt::format("{} {}", p, p.x + p.y) }
    fn main() { std::io::println("{}", caller(3)); }"#
);

differential!(
    a_generic_callee_returning_its_argument,
    ["caller", "id"],
    "s [1, 2]\n",
    r#"
    #[jit(always)]
    fn id<T>(x: T) -> T { x }
    #[jit(always)]
    fn caller(s: str, xs: [i64]) -> str { std::fmt::format("{} {}", id(s), id(xs)) }
    fn main() { std::io::println("{}", caller("s", [1, 2] as [i64])); }"#
);

differential!(
    a_heap_returning_callee_that_raises,
    ["caller", "pick"],
    "b\n",
    r#"
    #[jit(always)]
    fn pick(xs: [str], i: i64) -> str { xs[i] }
    #[jit(always)]
    fn caller(xs: [str], i: i64) -> str { pick(xs, i) + "" }
    fn main() {
        let xs = ["a", "b"] as [str];
        std::io::println("{}", caller(xs, 1));
        std::io::println("{}", caller(xs, 5));
    }"#
);

differential!(
    an_interpreted_callee_returning_a_string,
    ["caller"],
    "<x>\n",
    r#"
    #[jit(never)]
    fn wrap(s: str) -> str { "<" + s + ">" }
    #[jit(always)]
    fn caller(s: str) -> str { wrap(s) }
    fn main() { std::io::println("{}", caller("x")); }"#
);

differential!(
    a_heap_result_through_the_wrapper,
    ["caller", "relabel"],
    "L { name: \"r\" }\n",
    r#"
    struct L { name: str }
    #[jit(always)]
    fn relabel(l: L) -> L { L { name: l.name } }
    #[jit(always)]
    fn caller(r: record) -> str { std::fmt::format("{}", relabel(r)) }
    fn main() { std::io::println("{}", caller(@{ name: "r" })); }"#
);

differential!(
    heap_results_overwritten_in_a_loop,
    ["caller", "label"],
    "item 9 45\n",
    r#"
    #[jit(always)]
    fn label(i: i64) -> str { std::fmt::format("item {}", i) }
    #[jit(always)]
    fn caller(n: i64) -> str {
        let last = "";
        let total = 0;
        for i in 0..n { last = label(i); total = total + i; }
        std::fmt::format("{} {}", last, total)
    }
    fn main() { std::io::println("{}", caller(10)); }"#
);

differential!(
    a_recursive_function_building_a_list,
    ["build"],
    "[3, 2, 1]\n",
    r#"
    #[jit(always)]
    fn build(n: i64, out: [i64]) -> [i64] {
        if n == 0 { return out; }
        out.push(n);
        build(n - 1, out)
    }
    fn main() { std::io::println("{}", build(3, [] as [i64])); }"#
);

// ---- closures ---------------------------------------------------------------

differential!(
    closures_with_scalar_and_heap_captures,
    ["main::closure#0", "main::closure#1", "main::closure#2"],
    "19900 40800 500\n",
    r#"
    fn main() {
        let k = 5;
        let scale = 2.5;
        let name = "xur";
        let add = |x: i64| x + k;
        let named = |n: i64| name.len() + n * 2;
        let mul = |y: f64| y * scale;
        let a = 0;
        let b = 0;
        let f = 0.0;
        for i in 0..200 { a = a + add(i) - k; b = b + named(i) - 3 + k; f = f + mul(1.0); }
        std::io::println("{} {} {}", a, b, f);
    }"#
);

differential!(
    a_closure_calling_functions_and_nesting_closures,
    [
        "main::closure#0",
        "main::closure#0::closure#0",
        "twice",
        "apply"
    ],
    "40400\n",
    r#"
    fn twice(x: i64) -> i64 { x * 2 }
    fn apply(f: fn(i64) -> i64, x: i64) -> i64 { f(x) }
    fn main() {
        let k = 3;
        let outer = |x: i64| { let inner = |y: i64| twice(y) + k; apply(inner, x) };
        let t = 0;
        for i in 0..200 { t = t + outer(i); }
        std::io::println("{}", t);
    }"#
);

differential!(
    a_closure_assigning_a_scalar_capture_keeps_it,
    ["main::closure#0"],
    "20100 0\n",
    r#"
    fn main() {
        // Captured by value: `bump` keeps its own `count` across calls, and
        // `main`'s stays 0.
        let count = 0;
        let bump = || { count = count + 1; count };
        let t = 0;
        for i in 0..200 { t = t + bump(); }
        std::io::println("{} {}", t, count);
    }"#
);

differential!(
    closures_assigning_float_and_heap_captures_keep_them,
    ["main::closure#0", "main::closure#1", "main::closure#2"],
    "150 600 300 [297, 298, 299]\n",
    r#"
    fn main() {
        let total = 0.0;
        let log = "";
        let xs = [] as [i64];
        let add = |x: f64| { total = total + x; total };
        let note = |s: str| { log = log + s; log.len() };
        let grow = |x: i64| { xs = xs + [x]; xs };
        let a = 0.0;
        let n = 0;
        let g = [] as [i64];
        for i in 0..300 { a = add(0.5); n = note("ab"); g = grow(i); }
        std::io::println("{} {} {} {}", a, n, g.len(), g[297..]);
    }"#
);

differential!(
    a_closure_assigning_a_capture_on_some_paths,
    ["main::closure#0"],
    "100 200\n",
    r#"
    fn main() {
        // The capture is assigned only on even calls, and returned early on
        // odd ones: every exit keeps the latest value.
        let evens = 0;
        let calls = 0;
        let step = |i: i64| {
            if i % 2 == 1 { return evens; }
            evens = evens + 1;
            evens
        };
        let last = 0;
        for i in 0..200 { last = step(i); calls = calls + 1; }
        std::io::println("{} {}", last, calls);
    }"#
);

differential!(
    a_closure_assigning_a_capture_then_raising,
    ["main::closure#0"],
    "1500 200\n",
    r#"
    fn main() {
        let xs = [10, 20] as [i64];
        let seen = 0;
        let at = |i: i64| { seen = seen + 1; xs[i] };
        let t = 0;
        for i in 0..100 { t = t + at(i % 2); }
        for i in 0..100 { t = t + at(0) - at(1) + 10; }
        std::io::println("{} {}", t, 200);
        at(5);
    }"#
);

differential!(
    a_closure_reused_with_other_capture_types,
    ["make::closure#0"],
    "690 s7 17\n",
    r#"
    fn make(k: _) -> fn(i64) -> str { |x: i64| std::fmt::format("{}{}", k, x) }
    fn main() {
        let ints = make(1);
        let t = 0;
        for i in 0..200 { t = t + ints(i).len(); }
        // The same code with a string capture: the compiled code expects an
        // int, so this call is interpreted.
        let strs = make("s");
        std::io::println("{} {} {}", t, strs(7), ints(7));
    }"#
);

differential!(
    a_compiled_closure_that_raises,
    ["main::closure#0"],
    "3000\n",
    r#"
    fn main() {
        let xs = [10, 20] as [i64];
        let at = |i: i64| xs[i];
        let t = 0;
        for i in 0..200 { t = t + at(i % 2); }
        std::io::println("{}", t);
        std::io::println("{}", at(5));
    }"#
);

differential!(
    closures_called_by_native_code,
    ["main::closure#0"],
    "300 605\n",
    r#"
    fn main() {
        let offset = 7;
        let xs = [] as [i64];
        for i in 0..300 { xs.push(i); }
        let ys = xs.map(|x: i64| x * 2 + offset);
        std::io::println("{} {}", ys.len(), ys[299]);
    }"#
);

// ---- calls to untyped functions that can't compile ---------------------------

differential!(
    an_uncompilable_untyped_callee_is_called_through_the_vm,
    ["main::closure#0"],
    "45150\n",
    r#"
    fn noisy(n: i64) {
        // Can't compile (`as` builds a list), and ends in a match of
        // statements, so its result isn't a `()` literal.
        let xs = [] as [i64];
        xs.push(n);
        match n % 3 {
            0 => { xs.push(0); }
            1 => { xs.push(1); }
            _ => { xs.push(2); }
        }
    }
    fn main() {
        let t = 0;
        let f = |i: i64| { noisy(i); i + 1 };
        for i in 0..300 { t = t + f(i); }
        std::io::println("{}", t);
    }"#
);

differential!(
    an_uncompilable_untyped_callee_used_as_a_number,
    [],
    "4\n",
    r#"
    fn count(n: i64) {
        let xs = [] as [i64];
        for i in 0..n { xs.push(i); }
        xs.len()
    }
    // `count`'s result is held whole, so using it as a number can't compile:
    // `main` falls back rather than guess its type.
    #[jit(always)]
    fn main() {
        let a = count(2);
        std::io::println("{}", a + 2);
    }"#
);

// ---- method results typed by the method's declared return type --------------

differential!(
    a_method_result_takes_its_declared_type,
    ["bump"],
    "1005 2.5\n",
    r#"
    struct G { gold: i64, rate: f64 }
    impl G {
        fn get_gold(self) -> i64 { self.gold }
        fn scaled(self, by: f64) -> f64 { self.rate * by }
        fn report(self, v: i64, f: f64) { std::io::println("{} {}", v, f); }
    }
    #[jit(always)]
    fn bump(g: G) { g.report(g.get_gold() + 1000, g.scaled(2.0) + 0.5); }
    fn main() { bump(G { gold: 5, rate: 1.0 }); }
    "#
);

differential!(
    a_method_on_an_enum_and_one_returning_a_struct,
    ["total"],
    "17\n",
    r#"
    struct P { x: i64, y: i64 }
    enum Shape { Dot(i64), Line(i64, i64) }
    impl Shape {
        fn weight(self) -> i64 { match self { Shape::Dot(w) => w, Shape::Line(a, b) => a + b } }
        fn corner(self) -> P { P { x: self.weight(), y: 2 } }
    }
    #[jit(always)]
    fn total(s: Shape) -> i64 { s.weight() + s.corner().x - s.corner().y + 1 }
    fn main() { std::io::println("{}", total(Shape::Line(3, 6))); }
    "#
);

differential!(
    a_generic_or_unknown_method_result_stays_untyped,
    [],
    "3 5\n",
    r#"
    struct Box2<T> { v: T }
    impl<T> Box2<T> { fn get(self) -> T { self.v } }
    struct Plain { n: i64 }
    impl Plain { fn get(self) { self.n } }
    #[jit(always)]
    fn sum(b: Box2<i64>, p: Plain) -> str {
        std::fmt::format("{} {}", b.get(), p.get())
    }
    fn main() { std::io::println("{}", sum(Box2 { v: 3 }, Plain { n: 5 })); }
    "#
);

// ---- captures typed by their variables' declared types ----------------------

differential!(
    a_closure_calls_methods_on_a_captured_parameter,
    ["draw::closure#0"],
    "20900\n",
    r#"
    struct G { gold: i64 }
    impl G {
        fn get_gold(self) -> i64 { self.gold }
        fn set_gold(self, v: i64) -> G { G { gold: v } }
    }
    fn draw(game: G) -> i64 {
        let total = 0;
        let row = |x: i64| { let g = game.set_gold(game.get_gold() + x); g.gold };
        for i in 0..200 { total = total + row(i); }
        total
    }
    fn main() { std::io::println("{}", draw(G { gold: 5 })); }
    "#
);

differential!(
    nested_closures_see_a_let_declared_capture_type,
    ["main::closure#0", "main::closure#0::closure#0"],
    "61100\n",
    r#"
    struct P { x: i64, y: i64 }
    impl P { fn sum(self) -> i64 { self.x + self.y } }
    fn main() {
        let p: P = P { x: 3, y: 4 };
        let outer = |i: i64| {
            let inner = |j: i64| p.sum() + p.x * j;
            // A dynamic call's result has no static type, so `outer` only
            // passes it on.
            inner(i)
        };
        let t = 0;
        for i in 0..200 { t = t + outer(i); }
        std::io::println("{}", t);
    }
    "#
);

differential!(
    a_capture_no_longer_of_its_declared_type_interprets,
    ["make::closure#0"],
    "20100\n",
    r#"
    struct G { gold: i64 }
    impl G { fn get_gold(self) -> i64 { self.gold } }
    fn make(n: i64) -> fn(i64) -> i64 {
        let g: G = G { gold: n };
        // A declared type isn't checked on assignment.
        if n > 100 { g = "not a G"; }
        |x: i64| g.get_gold() + x
    }
    fn main() {
        let good = make(1);
        let t = 0;
        for i in 0..200 { t = t + good(i); }
        std::io::println("{}", t);
        let bad = make(500);
        std::io::println("{}", bad(1));
    }
    "#
);

// ---- untyped closure parameters, typed by the arguments they get ------------

differential!(
    untyped_callback_parameters_compile,
    [
        "main::closure#0",
        "main::closure#1",
        "main::closure#2",
        "main::closure#3"
    ],
    "150 300 2.5 true\n",
    r#"
    fn main() {
        let xs = [] as [i64];
        for i in 0..300 { xs.push(i); }
        let threshold = 149;
        let evens = xs.filter(|x| x % 2 == 0);
        let above = xs.filter(|x| x > threshold);
        let halves = xs.map(|x| x.to_float() / 2.0);
        let any_big = xs.any(|x| x >= 299);
        std::io::println("{} {} {} {}", evens.len(), above.len() * 2, halves[5], any_big);
    }"#
);

differential!(
    an_untyped_parameter_of_a_struct_resolves_its_methods,
    ["main::closure#0"],
    "44850\n",
    r#"
    struct P { x: i64 }
    impl P { fn twice(self) -> i64 { self.x * 2 } }
    fn main() {
        let ps = [] as [P];
        for i in 0..300 { ps.push(P { x: i }); }
        let total = 0;
        let add = |p| p.twice() + 1;
        for p in ps { total = total + add(p) - 1; }
        std::io::println("{}", total / 2);
    }"#
);

differential!(
    an_untyped_parameter_given_another_type_interprets,
    ["main::closure#0"],
    "39800 abab 3\n",
    r#"
    fn main() {
        let f = |x| x + x;
        let t = 0;
        for i in 0..200 { t = t + f(i); }
        // Compiled for an `i64` argument: a string or a float interprets.
        std::io::println("{} {} {}", t, f("ab"), f(1.5));
    }"#
);

differential!(
    a_capture_from_an_unannotated_let_has_its_value_s_type,
    ["main::closure#0"],
    "20300\n",
    r#"
    struct State { base: i64 }
    impl State {
        fn new() -> State { State { base: 1 } }
        fn offset(self) -> i64 { self.base }
    }
    fn main() {
        // No type written: the capture is typed by the value it holds.
        let state = State::new();
        let f = |x: i64| x + state.offset();
        let t = 0;
        for i in 0..200 { t = t + f(i); }
        std::io::println("{}", t + 200 - 100 * 2 + 200);
    }"#
);

// ---- list literals with a written element type -------------------------------

differential!(
    a_list_literal_with_a_written_type,
    ["triple", "bytes_of", "words"],
    "[3, 4, 7] [1, 200] [\"a\", \"b\"]\n",
    r#"
    #[jit(always)]
    fn triple(a: i64, b: i64) -> [i64] { [a, b, a + b] }
    #[jit(always)]
    fn bytes_of(a: i64, b: i64) -> [u8] { [a, b] }
    #[jit(always)]
    fn words(a: str) -> [str] { [a, "b"] }
    fn main() {
        std::io::println("{} {} {}", triple(3, 4), bytes_of(1, 200), words("a"));
    }"#
);

differential!(
    a_list_literal_item_out_of_range_raises,
    ["bytes_of"],
    "",
    r#"
    #[jit(always)]
    fn bytes_of(a: i64) -> [u8] { [a, 1] }
    fn main() { std::io::println("{}", bytes_of(300)); }"#
);

differential!(
    a_list_literal_item_of_the_wrong_type_raises,
    ["ints_of"],
    "[1, 2]\n",
    r#"
    #[jit(always)]
    fn ints_of(a: _) -> [i64] { [1, a] }
    fn main() {
        std::io::println("{}", ints_of(2));
        std::io::println("{}", ints_of("two"));
    }"#
);

// ---- scalar literals in heap registers ---------------------------------------

differential!(
    a_literal_compared_with_an_untyped_value,
    ["classify", "is_half", "is_on"],
    "one zero other true false true\n",
    r#"
    #[jit(always)]
    fn classify(id: _) -> str {
        if id == 1 { "one" } else if id == 0 { "zero" } else { "other" }
    }
    #[jit(always)]
    fn is_half(x: _) -> bool { x == 0.5 }
    #[jit(always)]
    fn is_on(flag: _) -> bool { flag == true }
    fn main() {
        std::io::println("{} {} {} {} {} {}",
            classify(1), classify(0), classify(7), is_half(0.5), is_half(1.5), is_on(true));
    }"#
);

differential!(
    an_enum_built_beside_an_untyped_param,
    ["fetch_user"],
    "alice none limited\n",
    r#"
    enum ApiResult<T> { Success(T), NotFound, RateLimited(i64) }
    #[jit(always)]
    fn fetch_user(id: _) -> ApiResult<str> {
        if id == 1 { ApiResult::Success("alice") }
        else if id == 0 { ApiResult::NotFound }
        else { ApiResult::RateLimited(60) }
    }
    fn show(r: ApiResult<str>) -> str {
        match r {
            ApiResult::Success(name) => name,
            ApiResult::NotFound => "none",
            ApiResult::RateLimited(_) => "limited",
        }
    }
    fn main() {
        std::io::println("{} {} {}", show(fetch_user(1)), show(fetch_user(0)), show(fetch_user(5)));
    }"#
);

differential!(
    a_literal_beside_an_untyped_method_result,
    ["main::closure#0", "main::closure#1"],
    "100 200\n",
    r#"
    use std::cell;
    fn main() {
        // `w.len()` and `counter.get()` have no declared result type, so the
        // literals beside them are heap values too.
        let long = 0;
        let is_long = |w| w.len() > 10;
        let counter = cell::Cell::new(0);
        let bump = || { let prev = counter.get(); counter.set(prev + 1); };
        for i in 0..200 {
            if is_long(if i % 2 == 0 { "bbbbbbbbbbbbb" } else { "a" }) { long = long + 1; }
            bump();
        }
        std::io::println("{} {}", long, counter.get());
    }"#
);

// ---- native method results and range bounds ---------------------------------

differential!(
    a_range_loop_bounded_by_a_native_u16_result,
    ["parse"],
    "[57005, 48879, 1337]\n",
    r#"
    #[jit(always)]
    fn parse(data: bytes) -> [i64] {
        let count = data.read_u16_le(0);
        let entries: [i64] = [];
        for i in 0..count {
            entries.push(data.read_u32_le(2 + i * 4));
        }
        entries
    }
    fn main() {
        let data = b"\x03\x00\xad\xde\x00\x00\xef\xbe\x00\x00\x39\x05\x00\x00";
        std::io::println("{}", parse(data));
    }"#
);

differential!(
    a_range_loop_with_a_negative_narrow_bound,
    ["span_sum"],
    "-2 -5\n",
    r#"
    #[jit(always)]
    fn span_sum(lo: i8, hi: u8) -> i64 {
        let total = 0;
        for i in lo..hi { total = total + i; }
        total
    }
    fn main() { std::io::println("{} {}", span_sum(-2, 2), span_sum(-5, 0) + 10); }"#
);

differential!(
    arithmetic_on_a_narrow_native_result,
    ["scaled", "longest"],
    "64 5\n",
    r#"
    #[jit(always)]
    fn scaled(data: bytes) -> u8 {
        let b = data.read_u8(0);
        b * 200
    }
    #[jit(always)]
    fn longest(words: [str]) -> i64 {
        let best = 0;
        for w in words { if w.len() > best { best = w.len(); } }
        best
    }
    fn main() {
        std::io::println("{} {}", scaled(b"\xc8"), longest(["ab", "abcde", "abc"]));
    }"#
);

// ---- integer literals in arithmetic ------------------------------------------

differential!(
    a_literal_takes_its_operands_type,
    ["scale", "mask", "below", "grow", "count_up"],
    "64 u8 255 4294967295 0 i64\n",
    r#"
    use std::any::type_of;
    // An integer literal takes the type of the operand it meets: `x * 200`
    // with a u8 `x` is u8 arithmetic, wrapping (40000 is 64 at 8 bits).
    #[jit(always)]
    fn scale(x: u8) -> u8 { x * 200 }
    #[jit(always)]
    fn mask(x: u16) -> u16 { x & 255 }
    #[jit(always)]
    fn below(x: u32) -> u32 { x - 1 }
    #[jit(always)]
    fn grow(x: u64) -> u64 { x + 1 }
    // Literals only: untyped, returned as one (reading as i64).
    #[jit(always)]
    fn count_up() {
        let i = 0;
        while i < 10 { i = i + 1; }
        i - 10
    }
    fn main() {
        let s = scale(200);
        let max = b"\xff\xff\xff\xff\xff\xff\xff\xff".read_u64_le(0);
        let c = count_up();
        std::io::println("{} {} {} {} {} {}",
            s, type_of(s), mask(65535), below(0), grow(max), type_of(c));
    }"#
);

differential!(
    a_literal_that_does_not_fit_its_operand_raises,
    [],
    "",
    r#"
    #[jit(always)]
    fn bump(x: u8) -> u8 { x + 300 }
    fn main() { std::io::println("{}", bump(1)); }"#
);

differential!(
    an_untyped_result_takes_the_type_it_meets_later,
    ["five", "main::closure#0"],
    "15 u8 212 u8\n",
    r#"
    use std::any::type_of;
    // `five` returns an untyped literal, and the closure adds an untyped
    // capture to untyped arguments, so both results meet the u8 as literals
    // do: they take its type.
    #[jit(always)]
    fn five() { 5 }
    fn main() {
        let byte: u8 = 10;
        let n = 3;
        let add_n = |x| x + n;
        let last = 0;
        let i = 0;
        while i < 200 { last = add_n(i); i = i + 1; }
        let sum = byte + five();
        let late = byte + last;
        std::io::println("{} {} {} {}", sum, type_of(sum), late, type_of(late));
    }"#
);

differential!(
    a_literal_retyped_by_its_let_stays_narrow,
    ["wraps"],
    "144 u8\n",
    r#"
    use std::any::type_of;
    #[jit(always)]
    fn wraps(y: u8) -> u8 {
        let x: u8 = 200;
        x * y
    }
    fn main() { let w = wraps(2); std::io::println("{} {}", w, type_of(w)); }"#
);

// ---- method calls on declared structs and enums ------------------------------

differential!(
    a_struct_method_call_is_a_direct_call,
    ["run", "Game::bonus", "Game::depth"],
    "4500 120\n",
    r#"
    // `game` is declared `Game`, so `game.bonus()` is `Game::bonus(game)`,
    // compiled into `run`'s group and called natively, recursion included.
    struct Game { gold: i64 }
    impl Game {
        fn bonus(self) -> i64 { self.gold * 2 }
        fn depth(self, n: i64) -> i64 { if n == 0 { 0 } else { self.gold + self.depth(n - 1) } }
    }
    #[jit(always)]
    fn run(game: Game) -> i64 {
        let t = 0;
        for i in 0..300 { t = t + game.bonus() + game.gold; }
        t
    }
    fn main() {
        let g = Game { gold: 5 };
        std::io::println("{} {}", run(g), run_depth(g));
    }
    #[jit(always)]
    fn run_depth(game: Game) -> i64 { game.depth(24) }"#
);

differential!(
    an_enum_method_call_is_a_direct_call,
    ["area", "Shape::area"],
    "12 3\n",
    r#"
    enum Shape { Rect(i64, i64), Line(i64) }
    impl Shape {
        fn area(self) -> i64 {
            match self { Shape::Rect(w, h) => w * h, Shape::Line(n) => n }
        }
    }
    #[jit(always)]
    fn area(shape: Shape) -> i64 { shape.area() }
    fn main() {
        std::io::println("{} {}", area(Shape::Rect(3, 4)), area(Shape::Line(3)));
    }"#
);

differential!(
    a_builtin_struct_method_stays_dynamic,
    ["size"],
    "8\n",
    r#"
    // `byte_size` isn't `P`'s own method: the VM's builtin struct method.
    struct P { x: i64 }
    #[jit(always)]
    fn size(p: P) -> i64 { p.byte_size() }
    fn main() { std::io::println("{}", size(P { x: 1 })); }"#
);

differential!(
    a_method_call_with_the_wrong_arity_raises,
    ["bad"],
    "",
    r#"
    struct Game { gold: i64 }
    impl Game { fn bonus(self) -> i64 { self.gold * 2 } }
    #[jit(always)]
    fn bad(g: Game) -> i64 { g.bonus(1) }
    fn main() { std::io::println("{}", bad(Game { gold: 5 })); }"#
);

differential!(
    a_method_call_on_a_captured_struct,
    ["main::closure#0", "Game::bonus"],
    "1990\n",
    r#"
    struct Game { gold: i64 }
    impl Game { fn bonus(self, by: i64) -> i64 { self.gold * by } }
    fn main() {
        let game: Game = Game { gold: 10 };
        let score = |by| game.bonus(by);
        let last = 0;
        let i = 0;
        while i < 200 { last = score(i); i = i + 1; }
        std::io::println("{}", last);
    }"#
);

// ---- type arguments ----------------------------------------------------------

differential!(
    a_matched_payload_has_its_type_argument,
    ["total", "Game::bonus"],
    "1500 0 30 -1 10\n",
    r#"
    // `o: Option<Game>` is checked down to the payload, so `game` in the
    // `Some` arm is a `Game` and `game.bonus()` a direct call.
    struct Game { gold: i64 }
    impl Game { fn bonus(self) -> i64 { self.gold * 2 } }
    #[jit(always)]
    fn total(o: Option<Game>) -> i64 {
        let t = 0;
        for i in 0..100 { t = t + match o { Some(game) => game.bonus() + game.gold, None => 0 }; }
        t
    }
    #[jit(always)]
    fn either(r: Result<Game, str>) -> i64 {
        match r { Ok(game) => game.bonus(), Err(e) => -1 }
    }
    #[jit(always)]
    fn nested(o: Option<Option<Game>>) -> i64 {
        match o { Some(Some(game)) => game.bonus(), Some(None) => 1, None => 0 }
    }
    fn main() {
        let g = Game { gold: 5 };
        std::io::println("{} {} {} {} {}", total(Some(g)), total(None),
            either(Ok(Game { gold: 15 })), either(Err("no")), nested(Some(Some(g))));
    }"#
);

differential!(
    a_list_typed_from_its_items_meets_a_type_argument,
    ["first"],
    "7\n",
    r#"
    // The list's element type comes from its items (`Option`); a written
    // `[Option<Game>]` accepts it, so an element isn't trusted to hold a Game.
    struct Game { gold: i64 }
    impl Game { fn bonus(self) -> i64 { self.gold + 2 } }
    #[jit(always)]
    fn first(xs: [Option<Game>]) -> i64 {
        match xs[0] { Some(game) => game.bonus(), None => 0 }
    }
    fn main() {
        let xs = [Some(Game { gold: 5 })];
        std::io::println("{}", first(xs));
    }"#
);

differential!(
    a_payload_of_the_wrong_type_raises,
    ["gold"],
    "",
    r#"
    struct Game { gold: i64 }
    #[jit(always)]
    fn gold(o: Option<Game>) -> i64 { match o { Some(g) => g.gold, None => 0 } }
    fn main() { std::io::println("{}", gold(Some(5))); }"#
);
