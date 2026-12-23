//! Number literals beside typed values, in declared variables and as
//! arguments: each takes the type the interpreter gives it, or raises where
//! it doesn't fit.

use super::*;

differential!(
    a_declared_counter_with_literal_bounds_compiles,
    ["sum", "wide_result"],
    "45 45\n",
    r#"
    #[jit(always)]
    fn sum() -> u32 { let n: u32 = 0; let s: u32 = 0; while n < 10 { s = s + n; n = n + 1; } s }
    #[jit(always)]
    fn wide_result() -> i64 {
        let n: u32 = 0;
        let s: i64 = 0;
        while n < 10 { s = s + (n as i64); n = n + 1; }
        s
    }
    fn main() { std::io::println("{} {}", sum(), wide_result()); }"#
);

differential!(
    an_f32_beside_a_literal_computes_as_an_f64,
    ["half", "below", "declared", "literal", "rem", "both", "sum"],
    "0.05000000074505806 true 0.05 0.1 0.10000000149011612 0.05000000074505806 0.15\n",
    r#"
    #[jit(always)]
    fn half(a: f32) -> f64 { a * 0.5 }
    #[jit(always)]
    fn below(a: f32) -> bool { 0.1 < a }
    #[jit(always)]
    fn declared(a: f32) -> f32 { let h: f32 = a * 0.5; h }
    #[jit(always)]
    fn literal() -> f32 { let x: f32 = 0.1; x }
    #[jit(always)]
    fn rem(a: f32) -> f64 { a % 0.3 }
    #[jit(always)]
    fn both(a: f32, b: f64) -> f64 { let k = 0.5; let r: f64 = a * k; let q = b * k; r + q - q }
    #[jit(always)]
    fn sum(a: f32) -> f32 { a + 0.05 }
    fn main() {
        std::io::println("{} {} {} {} {} {} {}",
            half(0.1), below(0.1), declared(0.1), literal(), rem(0.1), both(0.1, 0.25), sum(0.1));
    }"#
);

differential!(
    an_f32_accumulator_rounds_on_each_assignment,
    ["steps", "decays"],
    "1.0000001 0.34867844\n",
    r#"
    #[jit(always)]
    fn steps() -> f32 {
        let t: f32 = 0.0;
        for i in 0..10 { let next: f32 = t + 0.1; t = next; }
        t
    }
    #[jit(always)]
    fn decays(start: f32) -> f32 {
        let v = start;
        for i in 0..10 { v = (v * 0.9) as f32; }
        v
    }
    fn main() { std::io::println("{} {}", steps(), decays(1.0)); }"#
);

differential!(
    an_untyped_counter_beside_a_typed_bound_stays_wide,
    ["steps"],
    "3\n",
    r#"
    #[jit(always)]
    fn steps(n: u32) -> i64 {
        let i = 0;
        let rounds: i64 = 0;
        while i < n { i = i + 1500000000; rounds = rounds + 1; }
        rounds
    }
    fn main() { std::io::println("{}", steps(4000000000)); }"#
);

differential!(
    an_untyped_sum_that_does_not_fit_what_it_is_added_to_raises,
    ["sum"],
    "",
    r#"
    #[jit(always)]
    fn sum(n: u8) -> u8 { let i = 200; i = i + 100; n + i }
    fn main() { std::io::println("{}", sum(1)); }"#
);

differential!(
    a_literal_out_of_its_declared_type_raises,
    [],
    "",
    r#"
    #[jit(always)]
    fn f() -> u8 { let n: u8 = 300; n }
    fn main() { std::io::println("{}", f()); }"#
);

differential!(
    a_literal_out_of_the_other_operands_type_compares_by_value,
    [],
    "true false true false\n",
    r#"
    #[jit(always)]
    fn below(n: u8) -> bool { n < 300 }
    #[jit(always)]
    fn above(n: u8) -> bool { n > 300 }
    #[jit(always)]
    fn over_negative(n: u64) -> bool { n > -1 }
    #[jit(always)]
    fn is_negative(n: usize) -> bool { n == -1 }
    fn main() {
        std::io::println("{} {} {} {}",
            below(5), above(5), over_negative(0), is_negative(18446744073709551615));
    }"#
);

differential!(
    a_branch_picks_a_literal_for_a_declared_type,
    ["pick"],
    "255 1\n",
    r#"
    #[jit(always)]
    fn pick(high: bool) -> u8 { let x: u8 = if high { 255 } else { 1 }; x }
    fn main() { std::io::println("{} {}", pick(true), pick(false)); }"#
);

differential!(
    an_untyped_argument_takes_the_parameters_type,
    ["small", "caller"],
    "200\n",
    r#"
    #[jit(always)]
    fn small(n: u8) -> u8 { n }
    #[jit(always)]
    fn caller(add: bool) -> u8 { let i = 100; i = i + 100; if add { i = i + 100; } small(i) }
    fn main() { std::io::println("{}", caller(false)); std::io::println("{}", caller(true)); }"#
);

differential!(
    a_closure_with_an_untyped_capture_adds_it_as_its_parameters_type,
    [],
    "249\n",
    r#"
    #[jit(never)]
    fn main() {
        let step = 200;
        let add = |n: u8| n + step;
        let last: u8 = 0;
        for i in 0..5000 { last = add((i % 50) as u8); }
        std::io::println("{}", last);
        step = 300;
        let more = |n: u8| n + step;
        for i in 0..5000 { last = more((i % 50) as u8); }
        std::io::println("{}", last);
    }"#
);

differential!(
    casts_between_float_types_compile,
    ["narrow", "widen"],
    "0.1 0.10000000149011612\n",
    r#"
    #[jit(always)]
    fn narrow(x: f64) -> f32 { x as f32 }
    #[jit(always)]
    fn widen(x: f32) -> f64 { x as f64 }
    fn main() { std::io::println("{} {}", narrow(0.1), widen(0.1)); }"#
);

differential!(
    a_cast_value_takes_the_declared_type,
    ["wide", "narrow"],
    "i64 5 f32 0.1\n",
    r#"
    #[jit(always)]
    fn wide(n: i64) { let v: i64 = (n as i16); v }
    #[jit(always)]
    fn narrow(x: f32) { let v: f32 = (x as f64); v }
    fn main() {
        let (n, x) = (wide(5), narrow(0.1));
        std::io::println("{} {} {} {}", std::any::type_of(n), n, std::any::type_of(x), x);
    }"#
);

differential!(
    a_typed_let_leaves_the_variable_it_reads_as_it_was,
    ["int", "float"],
    "70005 0.1 0.10000000149011612\n",
    r#"
    #[jit(always)]
    fn int(a: i64) -> i64 { let n = 5; let m: u16 = n; let w = 70000 + n; w + a }
    #[jit(always)]
    fn float(x: f64) { let y: f32 = x; (x, y as f64) }
    fn main() {
        let (x, y) = float(0.1);
        std::io::println("{} {} {}", int(0), x, y);
    }"#
);

differential!(
    a_number_that_does_not_fit_a_second_let_is_named_there,
    [],
    "",
    r#"
    #[jit(always)]
    fn f(a: i16) -> i16 { let wide: i32 = 300; let small: u8 = wide; a }
    fn main() { std::io::println("{}", f(7)); }"#
);

differential!(
    a_usize_total_takes_untyped_integers,
    ["total"],
    "45\n",
    r#"
    #[jit(always)]
    fn total() -> usize { let t: usize = 0; let i = 0; while i < 10 { t = t + i; i = i + 1; } t }
    fn main() { std::io::println("{}", total()); }"#
);

/// A `usize` total that has been added to is a `u64`, which the error for an
/// integer that doesn't fit names.
#[test]
fn an_integer_that_does_not_fit_a_changing_total_names_its_type() {
    for (first, again) in [(0, false), (0, true), (1, false), (2, true)] {
        let src = format!(
            r#"
    #[jit(always)]
    fn total(first: i64) -> usize {{
        let t: usize = 5;
        let i = 1;
        for round in first..4 {{ i = i - 1; t = t + i; }}
        t
    }}
    #[jit(always)]
    fn copied(start: usize, again: bool) -> usize {{
        let i = 0;
        i = i - 1;
        if again {{ start = start * 1; }}
        let t = start;
        t + i
    }}
    fn main() {{ if {first} == 0 {{ copied(5, {again}); }} total({first}); }}"#
        );
        same_compiled_and_interpreted(&src, if first == 0 { &["copied"] } else { &["total"] });
    }
}

differential!(
    dynamic_values_cast_to_a_number_type_convert,
    [],
    "6 0.1 1.5\n",
    r#"
    #[jit(always)]
    fn int(v: _) { let x = v[0] as i32; x + x }
    #[jit(always)]
    fn narrow(v: _) { let x = v[1] as f32; x }
    #[jit(always)]
    fn declared(v: _) { let x: f32 = v[2]; x }
    fn main() {
        let v = (3 as i64, 0.1, 1.5);
        std::io::println("{} {} {}", int(v), narrow(v), declared(v));
    }"#
);

differential!(
    an_unwrapped_value_cast_to_an_integer_converts,
    [],
    "Some(6) None\n",
    r#"
    #[jit(always)]
    fn f(v: _) -> Option<i32> { let x = v? as i32; Some(x + x) }
    fn main() { std::io::println("{} {}", f(Some(3 as i64)), f(None)); }"#
);

const INT_TYPES: [&str; 6] = ["u8", "i32", "u32", "i64", "u64", "usize"];
const INT_LITERALS: [&str; 5] = ["3", "-1", "300", "5000000000", "9223372036854775807"];

/// Runs `f`, whose parameter has the type `ty` and is given `argument`,
/// compiled and interpreted: its result is the same number of the same type.
/// Adding a `u8` last tells an integer that is still untyped from an `i64`,
/// which the addition refuses.
///
/// Compiled code holds a `usize` as a `u64`, and hands it back as one, so
/// only its number is compared.
fn check_function(ty: &str, body: &str, argument: &str) {
    check_function_returning(ty, "", body, argument);
}

/// [`check_function`] with a `-> T` written after the parameters.
fn check_function_returning(ty: &str, returns: &str, body: &str, argument: &str) {
    let show_type = if ty == "usize" {
        ""
    } else {
        "std::io::println(\"{}\", std::any::type_of(r)); std::io::println(\"{}\", r + (1 as u8));"
    };
    let src = format!(
        "#[jit(always)]\nfn f(a: {ty}) {returns} {{ {body} }}\n\
         fn main() {{ let r = f({argument}); std::io::println(\"{{}}\", r); {show_type} }}"
    );
    // Shown if the runs differ.
    eprintln!("{src}\n");
    same_compiled_and_interpreted(&src, &[]);
}

#[test]
fn integers_beside_literals_match_the_interpreter() {
    for ty in INT_TYPES {
        for literal in INT_LITERALS {
            for op in ["+", "-", "*", "/", "%", "&", "<<", "<", "=="] {
                // As one operand, through an untyped variable, and declared.
                check_function(ty, &format!("a {op} {literal}"), "7");
                check_function(ty, &format!("let k = {literal}; k = k + 1; k {op} a"), "7");
                check_function(
                    ty,
                    &format!("let k: {ty} = {literal}; let r = k {op} a; r"),
                    "7",
                );
            }
        }
    }
}

#[test]
fn floats_beside_literals_match_the_interpreter() {
    for ty in ["f32", "f64"] {
        for literal in ["0.1", "16777217.0", "0.0"] {
            for op in ["+", "-", "*", "/", "%", "<", "==", "!="] {
                check_function(ty, &format!("a {op} {literal}"), "0.1");
                check_function(
                    ty,
                    &format!("let k: f32 = {literal}; let r = k {op} a; r"),
                    "0.1",
                );
                check_function(
                    ty,
                    &format!("let k = {literal}; let r = k {op} a; if k > 9.0 {{ k = a; }} r"),
                    "0.1",
                );
            }
        }
    }
}

#[test]
fn accumulators_of_every_type_match_the_interpreter() {
    for ty in INT_TYPES {
        for step in INT_LITERALS {
            for body in [
                format!("let s: {ty} = 0; for i in 0..4 {{ s = s + {step}; }} s"),
                format!("let s = 0; for i in 0..4 {{ s = s + {step}; }} s + a"),
                format!("let s = a; for i in 0..4 {{ s = s + {step}; }} s"),
                format!("let s = 0; let n = 0; while n < a {{ s = s + {step}; n = n + 1; }} s"),
            ] {
                check_function(ty, &body, "3");
                check_function_returning(ty, &format!("-> {ty}"), &body, "3");
                check_function_returning(ty, "-> i64", &body, "3");
            }
        }
    }
}

// An assignment converts as a `let` does, so a variable declared `f32` stays
// one and its loop compiles.
differential!(
    an_assigned_number_takes_the_declared_type,
    ["sum", "compound", "count", "wrap", "branch", "parameter"],
    "1.6500000953674316 13.250000953674316 15 44 0.10000000149011612 0.02500000037252903\n",
    r#"
    #[jit(always)]
    fn sum(x: f32, n: i64) -> f32 {
        let v: f32 = 0.0;
        for i in 0..n { v = v + x * 0.5; }
        v
    }
    #[jit(always)]
    fn compound(x: f32, n: i64) -> f32 {
        let v: f32 = 0.25;
        let i = 0;
        while i < n { v += x * 1.3; i += 1; }
        v
    }
    #[jit(always)]
    fn count(n: u32) -> u32 {
        let total: u32 = 0;
        let i: u32 = 0;
        while i < n { total = total + i; i = i + 1; }
        total
    }
    #[jit(always)]
    fn wrap(a: u8) -> u8 { let n: u8 = 200; n = n + a; n }
    #[jit(always)]
    fn branch(c: bool) -> f32 { let v: f32 = 0.5; if c { v = 0.1; } v }
    #[jit(always)]
    fn parameter(v: f32) -> f32 { v = v * 0.5; v *= 0.5; v }
    fn main() {
        std::io::println("{} {} {} {} {} {}",
            sum(1.1, 3) as f64, compound(1.0, 10) as f64, count(6), wrap(100),
            branch(true) as f64, parameter(0.1) as f64);
    }"#
);
