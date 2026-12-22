//! What a lone identifier in a pattern means: a new variable where the
//! pattern names a value, a constant or unit variant where it tests one.

use super::run;

#[test]
fn a_parameter_named_like_a_constant_binds() {
    let src = r#"
    const limit: i64 = 10;
    struct Marker;
    fn clamp(limit: i64, value: i64) -> i64 {
        if value > limit { limit } else { value }
    }
    fn main() {
        let add = |limit| limit + 1;
        let total = 0;
        for limit in 0..3 { total += limit; }
        let Marker = 7;
        std::io::println("{} {} {} {} {}", clamp(3, 5), add(1), total, Marker, limit);
    }"#;
    assert_eq!(run(src).unwrap(), "3 2 3 7 10\n");
}

#[test]
fn a_match_arm_named_like_a_constant_tests_it() {
    let src = r#"
    const limit: i64 = 10;
    fn describe(value: i64) -> str {
        match value { limit => "at the limit", other => "elsewhere" }
    }
    fn main() {
        std::io::println("{}, {}, {}", describe(10), describe(3), 10 is limit);
    }"#;
    assert_eq!(run(src).unwrap(), "at the limit, elsewhere, true\n");
}

#[test]
fn is_binds_for_the_condition_and_body() {
    let src = r#"
    fn main() {
        let a = Some(2);
        let b = Some(3);
        if a is Some(x) && b is Some(y) && x < y { std::io::println("{}", x + y); }
        if a is Some(v) { std::io::println("{}", v); }
        if b is Some(v) { std::io::println("{}", v); }
    }"#;
    assert_eq!(run(src).unwrap(), "5\n2\n3\n");
}
