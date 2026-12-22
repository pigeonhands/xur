//! Booleans, control flow, unit and strings.

use super::*;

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
