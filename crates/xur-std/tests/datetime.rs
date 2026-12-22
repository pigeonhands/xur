//! `std::datetime` from scripts.

mod common;

#[test]
fn a_bad_format_specifier_is_an_error_not_a_panic() {
    let error = common::error(
        r#"use std::datetime; use std::io;
fn main() { let d = datetime::from_timestamp(0).unwrap(); io::println("{}", d.format("%Q %")); }"#,
    );
    assert!(error.contains("format"), "{error}");
}

#[test]
fn adding_past_the_representable_range_is_an_error_not_a_panic() {
    for call in [
        "add_days(9000000000000000000)",
        "add_weeks(9000000000000000000)",
        "add_hours(9000000000000000000)",
        "add_minutes(9000000000000000000)",
        "add_seconds(9000000000000000000)",
        "add_months(9000000000000000000)",
        "add_months(-9000000000000000000)",
        "add_years(9000000000000000000)",
        "add_years(-9223372036854775807 - 1)",
        "add_years(300000)",
    ] {
        let error = common::error(&format!(
            "use std::datetime; use std::io;\nfn main() {{ let d = datetime::from_timestamp(0).unwrap(); io::println(\"{{}}\", d.{call}); }}"
        ));
        assert!(error.contains("out of range"), "{call}: {error}");
    }
}

#[test]
fn in_range_arithmetic_still_works() {
    let printed = common::output(
        r#"use std::datetime; use std::io;
fn main() {
    let d = datetime::from_timestamp(0).unwrap();
    io::println("{}", d.add_days(1).add_months(1).add_years(-1).iso());
    io::println("{}", d.format("%Y-%m-%d"));
}"#,
    );
    assert_eq!(printed, "1969-02-02T00:00:00+00:00\n1970-01-01\n");
}
