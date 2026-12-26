//! Integer literals cover every `i64` and every `u64`.

use super::run;

#[test]
fn the_least_i64_can_be_written() {
    let src = r#"
    fn main() {
        let least: i64 = -9223372036854775808;
        std::io::println("{} {}", least, -9223372036854775808 + 1);
    }"#;
    assert_eq!(
        run(src).unwrap(),
        "-9223372036854775808 -9223372036854775807\n"
    );
}

#[test]
fn literals_above_the_greatest_i64_are_u64() {
    let src = r#"
    fn main() {
        let all: u64 = 0xFFFF_FFFF_FFFF_FFFF;
        let high = 9223372036854775808;
        std::io::println("{} {} {}", all, high, std::any::type_of(high));
        std::io::println("{}", all - 1);
    }"#;
    assert_eq!(
        run(src).unwrap(),
        "18446744073709551615 9223372036854775808 u64\n18446744073709551614\n"
    );
}

#[test]
fn negative_and_large_literal_patterns() {
    let src = r#"
    fn describe(n: i64) -> str {
        match n { -1 => "minus one", -9223372036854775808 => "least", 0 => "zero", _ => "other" }
    }
    fn is_all(n: u64) -> bool {
        match n { 18446744073709551615 => true, _ => false }
    }
    fn main() {
        std::io::println("{} {} {} {}", describe(-1), describe(-9223372036854775808), describe(0), describe(1));
        std::io::println("{} {}", is_all(18446744073709551615), is_all(9223372036854775807));
        std::io::println("{}", (-1.5) is -1.5);
    }"#;
    assert_eq!(
        run(src).unwrap(),
        "minus one least zero other\ntrue false\ntrue\n"
    );
}

#[test]
fn float_exponents() {
    let src = r#"
    fn main() { std::io::println("{} {} {}", 1e3, 2.5e-1, 1E+2); }"#;
    assert_eq!(run(src).unwrap(), "1000 0.25 100\n");
}

#[test]
fn minus_after_an_operand_subtracts_and_a_sign_binds_looser_than_a_call() {
    let src = r#"
    fn main() {
        let a = 5;
        let xs = [1, 2, 3];
        std::io::println("{} {} {} {}", a - 1, a -1, a-1, xs[2] -1);
        std::io::println("{} {} {}", a - -1, a--1, - 1);
        std::io::println("{} {} {}", -1.abs(), (-1).abs(), -a.abs());
        std::io::println("{}", - 9223372036854775808);
    }"#;
    assert_eq!(
        run(src).unwrap(),
        "4 4 4 2\n6 6 -1\n-1 1 -5\n-9223372036854775808\n"
    );
}

#[test]
fn a_counter_that_only_met_literals_takes_the_type_of_the_parameter_it_is_passed_to() {
    let src = r#"
        use std::any;
        use std::io;
        fn wide(n: i64) -> _ { any::type_of(n) }
        fn narrow(n: u8) -> _ { any::type_of(n) }
        fn main() {
            let i = 0;
            while i < 3 { i = i + 1; }
            io::println("{} {} {}", wide(i), narrow(i), any::type_of(i as i64));
        }"#;
    assert_eq!(run(src), Ok("i64 u8 i64\n".into()));
    let too_large = "fn narrow(n: u8) {} fn main() { let i = 255; i = i + 1; narrow(i); }";
    assert_eq!(run(too_large), Err("expected `u8`, found 256".into()));
}
