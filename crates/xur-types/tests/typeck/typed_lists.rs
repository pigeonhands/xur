//! The checker follows typed lists as the runtime does: a written `[T]`
//! takes only lists of `T`s, and a typed list only items of its type.

use super::{assert_errors, assert_vars};

#[test]
fn a_literal_takes_the_type_of_its_items() {
    assert_vars(
        "fn main() {
    let ints = [1, 2];
    let strs = [\"a\"];
    let mixed = [1, \"a\"];
    let x: u8 = 1;
    let not_all_literals = [1, x];
}",
        &[
            ("ints", "[i64]"),
            ("strs", "[str]"),
            ("mixed", "[_]"),
            ("x", "u8"),
            ("not_all_literals", "[_]"),
        ],
    );
}

#[test]
fn a_written_list_type_requires_its_element_type() {
    assert_errors(
        "fn main() {
    let a: [i32] = [\"hello\"];
    let b: [i64] = [1];
    let c: [u8] = b;
}",
        &[
            "2:20: expected `[i32]`, found `[str]`",
            "4:19: expected `[u8]`, found `[i64]`",
        ],
    );
}

#[test]
fn an_untyped_list_passes_only_for_an_untyped_list_type() {
    assert_errors(
        "fn main() {
    let xs = [1, \"a\"];
    let a: [_] = xs;
    let b = xs as [i64];
    let c: [i64] = xs;
}",
        &["5:20: expected `[i64]`, found an untyped list"],
    );
}

#[test]
fn integer_literals_take_the_width_of_the_first_list_type_written() {
    assert_errors(
        "fn bytes(xs: [u8]) {}
fn words(xs: [u16]) {}
fn main() {
    let xs = [1, 2];
    bytes(xs);
    words(xs);
}",
        &["6:11: expected `[u16]`, found `[u8]`"],
    );
}

#[test]
fn a_literal_where_a_list_type_is_written_converts_its_items() {
    assert_errors(
        "fn main() {
    let x: u8 = 1;
    let xs: [i64] = [1, x];
}",
        &[],
    );
}

#[test]
fn a_variable_keeps_the_list_type_of_its_first_value() {
    assert_errors(
        "fn main() {
    let xs = [\"a\"];
    xs = [1];
}",
        &["3:10: expected `[str]`, found `[i64]`"],
    );
}

#[test]
fn a_typed_list_takes_only_items_of_its_type() {
    assert_errors(
        "fn main() {
    let xs = [1];
    xs.push(\"a\");
    xs.insert(0, \"b\");
    xs[0] = \"c\";
    let names = [];
    names.push(\"a\");
    names.push(2);
    let mixed = [1, \"a\"];
    mixed.push(true);
}",
        &[
            "3:13: expected `i64`, found `str`",
            "4:18: expected `i64`, found `str`",
            "5:13: expected `i64`, found `str`",
            "8:16: expected `str`, found `i64`",
        ],
    );
}

/// What an untyped list is inferred for (a list's items, a variable) takes
/// untyped lists, and typed ones, as the runtime does.
#[test]
fn an_untyped_list_goes_where_one_was_before() {
    assert_errors(
        "fn main() {
    let rows = [];
    rows.push([\"a\", 1]);
    rows.push([\"b\", 2]);
    rows.push([\"c\"]);
    rows[0] = [\"d\", 4];
    let row = [\"a\", 1];
    row = [\"b\", 2];
    row = [\"c\"];
    let groups = [[[\"a\", 1]]];
    groups.push([[\"b\", 2]]);
    let pair = (1, [\"a\", 1]);
    pair = (2, [\"b\", 2]);
}",
        &[],
    );
    assert_errors(
        "fn main() {
    let rows = [];
    rows.push([\"a\"]);
    rows.push([\"b\", 2]);
}",
        &["4:15: expected `[str]`, found an untyped list"],
    );
}

/// A list literal takes the float width it's declared with; a list that has
/// one already is of no other.
#[test]
fn a_list_of_floats_is_of_one_width() {
    assert_errors(
        "fn main() {
    let narrow: [f32] = [0.1, 0.2];
    let wide: [f64] = [0.1];
    let cast = wide as [f32];
    let single: f32 = 0.1;
    let widened: f64 = single;
    let wrong: [f32] = wide;
}",
        &["7:24: expected `[f32]`, found `[f64]`"],
    );
}
