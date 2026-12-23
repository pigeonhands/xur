//! Reads typed by declarations, parameter checks and heap results of direct calls.

use super::*;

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

// ---- a `let` with a struct, enum or record type ---------------------------

differential!(
    a_typed_let_turns_a_record_into_the_struct,
    ["f"],
    "P { x: 3 }\n",
    r#"
    struct P { x: i64 }
    #[jit(always)]
    fn f(n: i64) -> str { let p: P = @{ x: n }; std::fmt::format("{}", p) }
    fn main() { std::io::println("{}", f(3)); }"#
);

differential!(
    a_typed_let_of_the_wrong_struct_raises,
    ["f"],
    "",
    r#"
    struct P { x: i64 }
    struct Q { y: str }
    fn make(n: i64) { if n > 0 { Q { y: "q" } } else { P { x: n } } }
    #[jit(always)]
    fn f(n: i64) -> i64 { let p: P = make(n); 1 }
    fn main() { std::io::println("{}", f(3)); }"#
);

differential!(
    a_typed_let_turns_a_struct_into_a_record,
    ["f"],
    "{ x: 3 }\n",
    r#"
    struct P { x: i64 }
    #[jit(always)]
    fn f(n: i64) -> str { let r: record = P { x: n }; std::fmt::format("{}", r) }
    fn main() { std::io::println("{}", f(3)); }"#
);

// ---- a value read from a collection keeps its own width -------------------

differential!(
    bytes_elements_add_as_bytes,
    ["f", "g"],
    "44 44\n",
    r#"
    #[jit(always)]
    fn f(b: bytes) -> u8 { b[0] + b[1] }
    #[jit(always)]
    fn g(b: bytes) -> u8 { let t = 0; for x in b { t = t + x; } t }
    fn main() {
        let b = b"\xc8\x64";
        std::io::println("{} {}", f(b), g(b));
    }"#
);

differential!(
    typed_list_items_keep_their_width_in_a_loop,
    ["f"],
    "44\n",
    r#"
    #[jit(always)]
    fn f(xs: [u8]) -> u8 { let t = 0; for x in xs { t = t + x; } t }
    fn main() {
        let a: u8 = 200;
        let b: u8 = 100;
        std::io::println("{}", f([a, b]));
    }"#
);

#[test]
fn a_value_of_another_width_than_compiled_code_holds_it_as_raises() {
    // Nothing declares what `xs` holds, so `x` is taken for an `i64`; the
    // interpreter would add at the items' own width.
    let src = r#"
    #[jit(always)]
    fn f(xs: _) -> i64 { let t: i64 = 0; for x in xs { t = t + x; } t }
    fn main() {
        let a: u8 = 200;
        let b: u8 = 100;
        std::io::println("{}", f([a, b]));
    }"#;
    let outcome = run_files(&[("main.xur", src.to_owned())]);
    assert_eq!(outcome.events, ["f compiled"]);
    let error = outcome.error.expect("the item's width raises");
    assert_eq!(error.kind, xur_runtime::RuntimeErrorKind::Type);
    assert!(
        error
            .message
            .starts_with("compiled code holds this value as `i64`, found `u8`"),
        "{}",
        error.message
    );
}

// ---- a declared integer type converts a value of no known type ------------

// `xs: _` says nothing about its items, which arrive as `i64`s.

differential!(
    a_dynamic_result_returned_as_a_declared_integer,
    ["narrow", "wide"],
    "80 -1\n18446744073709551615\n",
    r#"
    #[jit(always)]
    fn narrow(xs: _, i: i64) -> i32 { if i < 0 { return -1; } xs[i] }
    #[jit(always)]
    fn wide(f: _) -> u64 { f() }
    fn main() {
        let big: u64 = 18446744073709551615;
        std::io::println("{} {}", narrow([80 as i64], 0), narrow([80 as i64], -1));
        std::io::println("{}", wide(|| big));
    }"#
);

differential!(
    a_let_with_an_integer_type_computes_at_that_width,
    ["f"],
    "-294967296\n",
    r#"
    #[jit(always)]
    fn f(xs: _) -> i32 { let x: i32 = xs[0]; x + x }
    fn main() { std::io::println("{}", f([2000000000 as i64])); }"#
);

differential!(
    a_let_from_the_arms_of_an_if_converts_each,
    [],
    "7 8\n",
    r#"
    #[jit(always)]
    fn f(xs: _, first: bool) -> i32 { let x: i32 = if first { xs[0] } else { xs[1] }; x }
    fn main() {
        let xs = [7 as i64, 8 as i64];
        std::io::println("{} {}", f(xs, true), f(xs, false));
    }"#
);

differential!(
    a_value_unwrapped_by_try_converts_to_the_declared_integer,
    [],
    "Some(6) None\n",
    r#"
    #[jit(always)]
    fn f(v: _) -> Option<i32> { let x: i32 = v?; Some(x + x) }
    fn main() { std::io::println("{} {}", f(Some(3 as i64)), f(None)); }"#
);

differential!(
    a_loop_item_converts_to_the_declared_integer,
    ["f"],
    "6\n",
    r#"
    #[jit(always)]
    fn f(xs: _) -> i32 { let t: i32 = 0; for x in xs { let y: i32 = x; t = t + y; } t }
    fn main() { std::io::println("{}", f([1 as i64, 2 as i64, 3 as i64])); }"#
);

differential!(
    a_dynamic_result_out_of_the_declared_range_raises,
    ["f"],
    "",
    r#"
    #[jit(always)]
    fn f(xs: _) -> i32 { let x: i32 = xs[0]; x + x }
    fn main() { std::io::println("{}", f([5000000000 as i64])); }"#
);

differential!(
    a_returned_dynamic_result_out_of_the_declared_range_raises,
    ["f"],
    "",
    r#"
    #[jit(always)]
    fn f(xs: _) -> usize { xs[0] }
    fn main() { std::io::println("{}", f([-1 as i64])); }"#
);

differential!(
    a_dynamic_result_that_is_no_integer_raises,
    ["f"],
    "",
    r#"
    #[jit(always)]
    fn f(xs: _) -> i32 { xs[0] }
    fn main() { std::io::println("{}", f(["a"])); }"#
);

#[test]
fn a_value_also_used_before_its_declared_type_is_not_converted() {
    // `v + n` is arithmetic at `v`'s own width when interpreted, whatever
    // `y` is declared, so `v` must not become an `i32`.
    let src = r#"
    #[jit(always)]
    fn f(xs: _, n: i32) -> i32 { let v = xs[0]; let sum = v + n; let y: i32 = v; y }
    fn main() { std::io::println("{}", f([5 as i64], 1)); }"#;
    let outcome = run_files(&[("main.xur", src.to_owned())]);
    assert_eq!(outcome.events, ["f compiled"]);
    let error = outcome.error.expect("the value's width raises");
    assert!(
        error
            .message
            .starts_with("compiled code holds this value as `i32`"),
        "{}",
        error.message
    );
}

differential!(
    a_slice_bound_too_large_for_a_range_raises,
    [],
    "",
    r#"
    #[jit(always)]
    fn f(xs: [i64], n: u64) -> i64 { let part = xs[0..n]; part.len() }
    fn main() {
        let huge: u64 = 18446744073709551615;
        std::io::println("{}", f([1, 2, 3], huge));
    }"#
);

// ---- a loop reads the live list --------------------------------------------

differential!(
    growing_a_list_while_iterating_it_raises,
    ["f"],
    "",
    r#"
    #[jit(always)]
    fn f(xs: [i64]) -> i64 { let t = 0; for x in xs { t = t + x; xs.push(x); } t }
    fn main() { std::io::println("{}", f([1, 2, 3])); }"#
);

differential!(
    shrinking_a_list_while_iterating_it_raises,
    ["f"],
    "",
    r#"
    #[jit(always)]
    fn f(names: [str]) -> i64 { let n = 0; for name in names { n = n + name.len(); names.pop(); } n }
    fn main() { std::io::println("{}", f(["a", "bc", "def"])); }"#
);

differential!(
    replacing_an_item_while_iterating_is_seen,
    ["f", "g"],
    "111 [1, 10, 100] abZ\n",
    r#"
    #[jit(always)]
    fn f(xs: [i64]) -> i64 {
        let t = 0;
        let i = 0;
        for x in xs {
            t = t + x;
            if i + 1 < xs.len() { xs[i + 1] = x * 10; }
            i = i + 1;
        }
        t
    }
    #[jit(always)]
    fn g(names: [str]) -> str {
        let all = "";
        for name in names { all = all + name; names[2] = "Z"; }
        all
    }
    fn main() {
        let xs = [1, 2, 3];
        std::io::println("{} {} {}", f(xs), xs, g(["a", "b", "c"]));
    }"#
);

differential!(
    a_list_iterated_to_its_end_and_again,
    ["f"],
    "12\n",
    r#"
    #[jit(always)]
    fn f(xs: [i64]) -> i64 { let t = 0; for x in xs { t = t + x; } for x in xs { t = t + x; } t }
    fn main() { std::io::println("{}", f([1, 2, 3])); }"#
);

differential!(
    growing_bytes_while_iterating_them_raises,
    ["f"],
    "",
    r#"
    #[jit(always)]
    fn f(b: bytes) -> i64 { let t = 0; for x in b { t = t + 1; b.push(1); } t }
    fn main() { std::io::println("{}", f(b"abc")); }"#
);

differential!(
    a_copy_of_a_list_can_be_iterated_while_the_list_changes,
    ["f"],
    "[1, 2, 3, 1, 2, 3]\n",
    r#"
    #[jit(always)]
    fn f(xs: [i64]) -> [i64] { for x in xs[..] { xs.push(x); } xs }
    fn main() { std::io::println("{}", f([1, 2, 3])); }"#
);

#[test]
fn a_list_changed_under_a_loop_raises_an_index_error_at_the_loop() {
    for attribute in ["#[jit(always)]", "#[jit(never)]"] {
        let src = format!(
            "{attribute}
fn f(xs: [i64]) -> i64 {{ let t = 0; for x in xs {{ t = t + x; xs.push(x); }} t }}
fn main() {{ f([1, 2, 3]); }}"
        );
        let outcome = run_files(&[("main.xur", src)]);
        let error = outcome.error.expect("the loop raises");
        assert_eq!(
            error.message,
            "the list changed while it was being iterated"
        );
        assert_eq!(error.kind, xur_runtime::RuntimeErrorKind::Index);
        let (place, _) = error.place.expect("the error is placed");
        assert!(place.starts_with("main.xur:2:"), "{place}");
    }
}

// ---- an `f32` where an `f64` is declared -----------------------------------

// `read_f32_le` gives a real `f32`, as a native call or a game's field does;
// nothing converts it where it is stored.

differential!(
    an_f32_kept_where_an_f64_is_declared_is_read_as_one,
    ["scaled"],
    "3 2.5\n",
    r#"
    use std::cell;
    struct Label { x: f64 }
    #[jit(always)]
    fn scaled(labels: cell::Cell<[Label]>, width: cell::Cell<f64>) -> str {
        let w = width.get();
        if w <= 0.0 { return "none"; }
        let out = "";
        for label in labels.get() { out = std::fmt::format("{} {}", label.x * w, label.x + 1.0); }
        out
    }
    fn main() {
        let width: cell::Cell<f64> = cell::new(0.0);
        width.set(b"\x00\x00\x00\x40".read_f32_le(0));
        let x = b"\x00\x00\xc0\x3f".read_f32_le(0);
        std::io::println("{}", scaled(cell::new([Label { x: x }]), width));
    }"#
);

differential!(
    an_f32_passed_returned_or_added_as_an_f64,
    [],
    "1.75\n1.5\n1.5\n3\n",
    r#"
    struct Label { x: f64 }
    #[jit(always)]
    fn argument(x: f64) -> f64 { x + 0.25 }
    #[jit(always)]
    fn field(l: Label) -> f64 { l.x }
    #[jit(always)]
    fn item(xs: _) -> f64 { let x: f64 = xs[0]; x }
    #[jit(always)]
    fn total(xs: _) -> f64 { let t = 0.0; for x in xs { t = t + x; } t }
    fn main() {
        let v = b"\x00\x00\xc0\x3f".read_f32_le(0);
        std::io::println("{}", argument(v));
        std::io::println("{}", field(Label { x: v }));
        std::io::println("{}", item([v]));
        std::io::println("{}", total([v, v]));
    }"#
);
