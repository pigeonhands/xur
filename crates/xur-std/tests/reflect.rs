//! `std::reflect` layouts, checked with sizes and offsets a script can pass.

mod common;

use common::{error, output};

#[test]
fn func_calls_reports_a_functions_static_call_graph() {
    let message = output(
        r#"
use std::io;
use std::reflect::func;
fn a() -> i64 { b() + c() }
fn b() -> i64 { 1 }
fn c() -> i64 { 2 }
fn via(f: fn() -> i64, text: str) -> i64 { let _ = text.len(); f() }
fn main() {
    for call in func::calls(a) {
        let kind = match call.kind {
            func::CallKind::Direct => "direct",
            func::CallKind::Method => "method",
            func::CallKind::Dynamic => "dynamic",
        };
        io::println("a: {} {}", kind, call.name);
    }
    for call in func::calls(via) {
        let kind = match call.kind {
            func::CallKind::Direct => "direct",
            func::CallKind::Method => "method",
            func::CallKind::Dynamic => "dynamic",
        };
        io::println("via: {} {}", kind, call.name);
    }
}
"#,
    );
    assert!(message.contains("a: direct b"), "{message}");
    assert!(message.contains("a: direct c"), "{message}");
    assert!(message.contains("via: method len"), "{message}");
    assert!(message.contains("via: dynamic "), "{message}");
}

#[test]
fn reading_at_the_largest_offset_is_an_error() {
    let message = output(
        r#"
use std::io;
use std::reflect;
fn main() {
    let layout = reflect::Layout::new("H").field("a", "u32");
    match layout.read(b"abcd", 9223372036854775807) {
        Ok(_) => io::println("read"),
        Err(message) => io::println("{}", message),
    }
}
"#,
    );
    assert!(message.contains("needs 4 byte(s)"), "{message}");
}

#[test]
fn writing_at_the_largest_offset_is_an_error() {
    let message = error(
        r#"
use std::reflect;
fn main() {
    let layout = reflect::Layout::new("H").field("a", "u32");
    layout.write(b"abcd", 9223372036854775807, (1,));
}
"#,
    );
    assert!(message.contains("needs 4 byte(s)"), "{message}");
}

#[test]
fn a_field_placed_past_the_size_limit_is_an_error() {
    let message = error(
        r#"
use std::reflect;
fn main() {
    reflect::Layout::new("H").field_at("a", "u64", 9223372036854775807);
}
"#,
    );
    assert!(message.contains("`H` is larger than"), "{message}");
}

#[test]
fn a_byte_field_longer_than_the_size_limit_is_an_error() {
    let message = error(
        r#"
use std::reflect;
fn main() {
    reflect::Layout::new("H")
        .bytes("a", 9223372036854775807)
        .bytes("b", 9223372036854775807)
        .bytes("c", 9223372036854775807);
}
"#,
    );
    assert!(message.contains("`H` is larger than"), "{message}");
    let message = error(
        r#"
use std::reflect;
fn main() {
    reflect::Layout::new("H").bytes("a", 4611686018427387904);
}
"#,
    );
    assert!(message.contains("`H` is larger than"), "{message}");
}

#[test]
fn layouts_nest_only_so_deep() {
    let message = error(
        r#"
use std::reflect;
fn main() {
    let layout = reflect::Layout::new("x").field("a", "u8");
    for _ in 0..100 {
        layout = reflect::Layout::new("x").nested("inner", layout);
    }
}
"#,
    );
    assert!(message.contains("nested too deeply"), "{message}");
}

#[test]
fn a_nested_layout_still_reads_its_fields() {
    let printed = output(
        r#"
use std::io;
use std::reflect;
fn main() {
    let inner = reflect::Layout::new("Inner").field("a", "u8").field("b", "u8");
    let outer = reflect::Layout::new("Outer").field("tag", "u8").nested("inner", inner);
    io::println("{}", outer.size());
}
"#,
    );
    assert_eq!(printed, "3\n");
}
