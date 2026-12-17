//! A written type spelled like a builtin means the builtin, even where a
//! module of that name is in scope, as the resolver decides it.

use super::{assert_errors, assert_vars};

#[test]
fn a_written_bytes_is_the_type_with_std_bytes_in_scope() {
    assert_errors(
        "use std::bytes;
fn len(b: bytes) -> i64 { b.len() }
fn main() {
    len(\"not bytes\");
    let x: bytes = 5;
}",
        &[
            "4:9: expected `bytes`, found `str`",
            "5:20: expected `bytes`, found `i64`",
        ],
    );
    assert_vars(
        "use std::bytes;
fn main() {
    let b: bytes = bytes::zeroed(2);
}",
        &[("b", "bytes")],
    );
}
