//! The plain-value modules (`fmt`, `env`, `cli`, `list`) from scripts.

mod common;

#[test]
fn hex_of_a_negative_integer_is_its_own_width() {
    let printed = common::output(
        r#"use std::io;
fn main() {
    let small: i8 = -1;
    let word: i32 = -2;
    io::println("{:x} {:X} {:x} {:x}", small, word, -1, 255);
}"#,
    );
    assert_eq!(printed, "ff FFFFFFFE ffffffffffffffff ff\n");
}

#[test]
fn env_rejects_names_the_os_cannot_hold() {
    for call in [
        r#"env::set("", "x")"#,
        r#"env::set("A=B", "x")"#,
        "env::set(\"A\\0B\", \"x\")",
        "env::set(\"XUR_STD_TEST_NUL\", \"x\\0y\")",
        r#"env::remove("")"#,
        r#"env::remove("A=B")"#,
    ] {
        let error = common::error(&format!("use std::env;\nfn main() {{ {call}; }}"));
        assert!(error.contains("environment variable"), "{call}: {error}");
    }
    let printed = common::output(
        r#"use std::env; use std::io;
fn main() {
    env::set("XUR_STD_TEST_ROUND_TRIP", "value");
    io::println("{}", env::get("XUR_STD_TEST_ROUND_TRIP"));
    io::println("{}", env::vars().any(|pair| pair[0] == "XUR_STD_TEST_ROUND_TRIP"));
    env::remove("XUR_STD_TEST_ROUND_TRIP");
    io::println("{}", env::get("XUR_STD_TEST_ROUND_TRIP"));
}"#,
    );
    assert_eq!(printed, "Some(\"value\")\ntrue\nNone\n");
}

#[test]
fn cli_parse_rejects_a_malformed_flag_name() {
    for spec in [
        r#"["name", "flag"]"#,
        r#"["--name", "n", "flag"]"#,
        r#"["-", "flag"]"#,
        r#"["--", "flag"]"#,
    ] {
        let error = common::error(&format!(
            "use std::cli;\nfn main() {{ cli::parse([{spec}]); }}"
        ));
        assert!(error.contains("isn't a flag name"), "{spec}: {error}");
    }
    let printed = common::output(
        r#"use std::cli; use std::io;
fn main() {
    let options = cli::parse([["--verbose", "-v", "flag"], ["--out", "option"]]).unwrap();
    io::println("{} {}", options.verbose, options.out);
}"#,
    );
    assert_eq!(printed, "false None\n");
}

#[test]
fn sort_by_survives_a_comparator_that_is_not_an_order() {
    let printed = common::output(
        r#"use std::io;
fn main() {
    let numbers = [];
    for i in 0..200 { numbers.push((i * 7919) % 211); }
    // Never consistent: every element is "greater" than every other.
    io::println("{}", numbers.sort_by(|a, b| 1).len());
    io::println("{}", numbers.sort_by(|a, b| if (a + b) % 3 == 0 { -1 } else { 1 }).len());
    let many = [];
    let state = 12345;
    for i in 0..5000 { many.push(i); }
    let calls = [0];
    let sorted = many.sort_by(|a, b| {
        calls[0] = (calls[0] * 1103515245 + 12345) % 2147483648;
        (calls[0] / 65536) % 3 - 1
    });
    io::println("{}", sorted.len());
    io::println("{}", [3, 1, 2].sort_by(|a, b| a - b));
    io::println("{}", [(1, "b"), (0, "z"), (1, "a")].sort_by(|a, b| a.0 - b.0));
}"#,
    );
    assert_eq!(
        printed,
        "200\n200\n5000\n[1, 2, 3]\n[(0, \"z\"), (1, \"b\"), (1, \"a\")]\n"
    );
}

#[test]
fn sort_by_stops_at_the_comparators_first_error() {
    let error = common::error(
        r#"fn main() {
    let numbers = [];
    for i in 0..100 { numbers.push(100 - i); }
    numbers.sort_by(|a, b| if a == 50 { std::panic("stop at fifty") } else { a - b });
}"#,
    );
    assert!(error.contains("stop at fifty"), "{error}");
}

#[test]
fn scanning_from_a_null_pointer_raises() {
    for (call, expected) in [
        ("mem::scan(ptr::null(), 16, \"90\")", "null pointer"),
        ("mem::scan_all(ptr::null(), 16, \"90\")", "null pointer"),
    ] {
        let error = common::error(&format!(
            "use std::mem;\nuse std::ptr;\nfn main() {{ {call}; }}"
        ));
        assert!(error.contains(expected), "{call}: {error}");
    }
}

#[test]
fn reading_more_bytes_than_can_be_allocated_raises() {
    let error = common::error(
        "use std::mem;\nfn main() { let page = mem::alloc_page(4096); mem::read_bytes(page, 9223372036854775807); }",
    );
    assert!(error.contains("cannot allocate"), "{error}");
}

#[test]
fn a_pattern_is_found_in_memory_and_in_a_buffer() {
    let printed = common::output(
        r#"use std::io;
use std::mem;
use std::bytes;
fn main() {
    let page = mem::alloc_page(4096);
    mem::write_bytes(page, b"\x01\x02\x03\x04");
    io::println("{}", mem::scan(page, 4096, "02 ?? 04").is_some());
    io::println("{}", mem::scan(b"\x01\x02\x03\x04", "02 ?? 04"));
    io::println("{}", mem::read_bytes(page, 4));
}"#,
    );
    assert!(printed.starts_with("true\nSome(1)\n"), "{printed}");
}
