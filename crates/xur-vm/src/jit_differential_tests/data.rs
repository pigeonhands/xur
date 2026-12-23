//! Lists, structs, enums, tuples, `?`, closures, generics and methods.

use super::*;

// ---- lists ----------------------------------------------------------------

differential!(
    list_indexing_and_mutation,
    [],
    "[1, 20, 3] 24 3\n",
    r#"
    #[jit(always)]
    fn f(n: i64) -> str {
        let xs = [1, 2, 3];
        xs[1] = xs[1] * 10;
        let total = 0;
        for x in xs { total = total + x; }
        std::fmt::format("{} {} {}", xs, total, xs.len())
    }
    fn main() { std::io::println("{}", f(0)); }"#
);

differential!(
    list_index_out_of_bounds,
    ["f"],
    "",
    r#"
    #[jit(always)]
    fn f(i: i64) -> i64 { let xs = [1, 2, 3]; xs[i] }
    fn main() { std::io::println("{}", f(3)); }"#
);

differential!(
    list_negative_index,
    ["f"],
    "",
    r#"
    #[jit(always)]
    fn f(i: i64) -> i64 { let xs = [1, 2, 3]; xs[i] }
    fn main() { std::io::println("{}", f(-1)); }"#
);

differential!(
    list_slices,
    ["f"],
    "[2, 3]\n",
    r#"
    #[jit(always)]
    fn f(a: i64, b: i64) -> str { let xs = [1, 2, 3, 4, 5]; std::fmt::format("{}", xs[a..b]) }
    fn main() {
        std::io::println("{}", f(1, 3));
        std::io::println("{}", f(3, 1));
    }"#
);

differential!(
    list_aliasing_after_copy,
    ["f"],
    "[9, 2] [9, 2]\n",
    r#"
    #[jit(always)]
    fn f() -> str {
        let a = [1, 2];
        let b = a;
        a[0] = 9;
        std::fmt::format("{} {}", a, b)
    }
    fn main() { std::io::println("{}", f()); }"#
);

// ---- structs, enums, tuples ----------------------------------------------

differential!(
    struct_params_are_by_value,
    ["bump"],
    "2 1\n",
    r#"
    struct P { x: i64 }
    #[jit(always)]
    fn bump(p: P) -> i64 { let q = p; q.x = q.x + 1; q.x }
    fn main() {
        let p = P { x: 1 };
        let r = bump(p);
        std::io::println("{} {}", r, p.x);
    }"#
);

differential!(
    struct_field_mutation_through_mut_param_copy,
    ["f"],
    "2 7\n",
    r#"
    struct P { x: i64, y: i64 }
    #[jit(always)]
    fn f(p: P) -> P { p.x = p.y; p.y = 7; p }
    fn main() { let q = f(P { x: 1, y: 2 }); std::io::println("{} {}", q.x, q.y); }"#
);

differential!(
    enum_match_with_guards_and_bindings,
    ["area"],
    "12 3 0 -1\n",
    r#"
    enum Shape { Rect(i64, i64), Square(i64), Empty }
    #[jit(always)]
    fn area(s: Shape) -> i64 {
        match s {
            Shape::Rect(w, h) => if w < 0 || h < 0 { -1 } else { w * h },
            Shape::Square(n) => n,
            Shape::Empty => 0,
        }
    }
    fn main() {
        std::io::println("{} {} {} {}",
            area(Shape::Rect(3, 4)), area(Shape::Square(3)), area(Shape::Empty), area(Shape::Rect(-1, 2)));
    }"#
);

differential!(
    nested_option_match,
    ["f"],
    "3 -1 -2\n",
    r#"
    #[jit(always)]
    fn f(o: Option<Option<i64>>) -> i64 {
        match o { Some(Some(n)) => n, Some(None) => -1, None => -2 }
    }
    fn main() { std::io::println("{} {} {}", f(Some(Some(3))), f(Some(None)), f(None)); }"#
);

differential!(
    tuples_build_and_destructure,
    ["f"],
    "3 1\n",
    r#"
    #[jit(always)]
    fn f(a: i64, b: i64) -> (i64, i64) { let t = (a, b); let (x, y) = t; (y, x) }
    fn main() { let (p, q) = f(1, 3); std::io::println("{} {}", p, q); }"#
);

differential!(
    match_with_early_return_arms,
    ["f"],
    "3 -1 -2\n",
    r#"
    struct K { x: i64 }
    #[jit(always)]
    fn f(a: Option<K>, b: Option<K>) -> i64 {
        let x = match a { Some(k) => k, None => return -1 };
        let y = match b { Some(k) => k, None => return -2 };
        x.x + y.x
    }
    fn main() {
        std::io::println("{} {} {}",
            f(Some(K { x: 1 }), Some(K { x: 2 })), f(None, Some(K { x: 2 })), f(Some(K { x: 1 }), None));
    }"#
);

differential!(
    non_exhaustive_match_raises,
    [],
    "10\n",
    r#"
    #[jit(always)]
    fn f(x: i64) -> i64 { match x { 1 => 10, 2 => 20 } }
    fn main() { std::io::println("{}", f(1)); std::io::println("{}", f(3)); }"#
);

// ---- Result and ? ---------------------------------------------------------

differential!(
    question_mark_propagates,
    [],
    "Ok(6)\nErr(\"negative\")\nErr(\"negative\")\n",
    r#"
    fn parse(x: i64) -> Result<i64, str> { if x < 0 { Err("negative") } else { Ok(x * 2) } }
    #[jit(always)]
    fn f(a: i64, b: i64) -> Result<i64, str> { let x = parse(a)?; let y = parse(b)?; Ok(x + y) }
    fn main() {
        std::io::println("{}", f(1, 2));
        std::io::println("{}", f(-1, 2));
        std::io::println("{}", f(1, -2));
    }"#
);

differential!(
    unwrap_on_none_raises,
    ["f"],
    "2\n",
    r#"
    #[jit(always)]
    fn f(o: Option<i64>) -> i64 { o.unwrap() + 1 }
    fn main() { std::io::println("{}", f(Some(1))); std::io::println("{}", f(None)); }"#
);

// ---- closures, generics, methods -----------------------------------------

differential!(
    closures_capture_by_value,
    ["f"],
    "6 100\n",
    r#"
    #[jit(always)]
    fn f(n: i64) -> str {
        let k = n;
        let add = |x: i64| x + k;
        k = 100;
        std::fmt::format("{} {}", add(1), k)
    }
    fn main() { std::io::println("{}", f(5)); }"#
);

differential!(
    generic_identity_over_many_types,
    ["id"],
    "1 2.5 s true [1, 2]\n",
    r#"
    #[jit(always)]
    fn id<T>(x: T) -> T { x }
    fn main() {
        std::io::println("{} {} {} {} {}", id(1), id(2.5), id("s"), id(true), id([1, 2]));
    }"#
);

differential!(
    methods_on_self_and_chaining,
    ["Counter::add", "Counter::total"],
    "6\n",
    r#"
    struct Counter { n: i64 }
    impl Counter {
        #[jit(always)]
        fn add(self, k: i64) -> Counter { Counter { n: self.n + k } }
        #[jit(always)]
        fn total(self) -> i64 { self.n }
    }
    fn main() { std::io::println("{}", Counter { n: 1 }.add(2).add(3).total()); }"#
);

differential!(
    constants_inside_compiled_code,
    ["f"],
    "x12\n",
    r#"
    const SCALE: i64 = 3;
    const NAME: str = "x";
    #[jit(always)]
    fn f(n: i64) -> str { std::fmt::format("{}{}", NAME, n * SCALE) }
    fn main() { std::io::println("{}", f(4)); }"#
);

// ---- hot paths: the adaptive JIT compiling mid-run -------------------------

differential!(
    compiled_callee_in_a_hot_loop,
    ["drive", "step"],
    "234408\n",
    r#"
    #[jit(always)]
    fn step(acc: i64, i: i64) -> i64 { (acc * 31 + i) % 1000003 }
    #[jit(always)]
    fn drive(n: i64) -> i64 { let a = 7; for i in 0..n { a = step(a, i); } a }
    fn main() { std::io::println("{}", drive(5000)); }"#
);

// ---- more heap values than one word of the liveness mask ------------------

/// A function holding `count` strings at once, each made by its own call,
/// and joining every one of them: more than the 64 a single mask word marks.
fn many_strings(count: usize, fail_at: Option<usize>) -> String {
    let mut body = String::new();
    for index in 0..count {
        body.push_str(&format!("        let s{index} = tag({index});\n"));
        if fail_at == Some(index) {
            body.push_str("        let stop = 1 / (n - n);\n");
        }
    }
    let joined: Vec<String> = (0..count).map(|index| format!("s{index}")).collect();
    format!(
        r#"
    fn tag(i: i64) -> str {{ std::fmt::format("<{{}}>", i) }}
    #[jit(always)]
    fn build(n: i64) -> str {{
{body}        {}
    }}
    fn main() {{ std::io::println("{{}}", build(3)); }}"#,
        joined.join(" + ")
    )
}

#[test]
fn a_function_holding_more_heap_values_than_one_mask_word_compiles() {
    let printed = same_compiled_and_interpreted(&many_strings(100, None), &["build"]);
    let expected: String = (0..100).map(|index| format!("<{index}>")).collect();
    assert_eq!(printed, format!("{expected}\n"));
}

#[test]
fn an_error_drops_the_heap_values_of_every_mask_word() {
    // Raised with 91 strings live, across two words of the mask.
    let printed = same_compiled_and_interpreted(&many_strings(100, Some(90)), &["build"]);
    assert_eq!(printed, "");
}

#[test]
fn a_function_holding_too_many_heap_values_is_interpreted() {
    let outcome = run_files(&[("main.xur", many_strings(300, None))]);
    assert_eq!(
        outcome.events[0],
        "build fallback: more than 256 heap values"
    );
    assert!(outcome.error.is_none());
}

// ---- assigning a field of a local in place ---------------------------------

differential!(
    a_field_assigned_in_a_loop_accumulates,
    ["count"],
    "1000 3\n",
    r#"
    struct Counter { hits: i64, name: str }
    #[jit(always)]
    fn count(n: i64) -> Counter {
        let c = Counter { hits: 0, name: "" };
        let i = 0;
        while i < n { c.hits = c.hits + 1; c.name = c.name + "x"; i = i + 1; }
        c.name = std::fmt::format("{}", c.name.len() - 997);
        c
    }
    fn main() { let c = count(1000); std::io::println("{} {}", c.hits, c.name); }"#
);

differential!(
    assigning_a_field_leaves_every_other_holder_of_the_struct_alone,
    ["change"],
    "9 1 1 1\n",
    r#"
    struct P { x: i64 }
    #[jit(always)]
    fn change(p: P, keep: [P]) -> i64 {
        let before = p;
        let list = [p, p];
        p.x = 9;
        keep[0].x + before.x * 0 + p.x - list[0].x - list[1].x + before.x
    }
    fn main() {
        let mine = P { x: 1 };
        let kept = [mine];
        let got = change(mine, kept);
        std::io::println("{} {} {} {}", got + 1 - mine.x, mine.x, kept[0].x, mine.x);
    }"#
);

differential!(
    a_field_assigned_from_the_struct_itself,
    ["nest"],
    "2 1\n",
    r#"
    struct Node { depth: i64, inner: Option<Node> }
    #[jit(always)]
    fn nest(n: Node) -> Node { n.inner = Some(n); n.depth = n.depth + 1; n }
    fn main() {
        let n = nest(Node { depth: 1, inner: None });
        match n.inner { Some(inner) => std::io::println("{} {}", n.depth, inner.depth), None => {} }
    }"#
);

differential!(
    assigning_a_field_a_value_of_the_wrong_type_raises,
    ["spoil"],
    "",
    r#"
    struct P { x: i64, tag: str }
    #[jit(always)]
    fn spoil<T>(p: P, tag: T) -> P { p.x = 5; p.tag = tag; p }
    fn main() { std::io::println("{}", spoil(P { x: 1, tag: "a" }, 7).x); }"#
);

differential!(
    assigning_a_field_the_value_does_not_have_raises,
    ["poke"],
    "1\n",
    r#"
    struct P { x: i64 }
    struct Q { y: i64 }
    #[jit(always)]
    fn poke<T>(v: T) -> i64 { let w = v; w.y = 2; 1 }
    fn main() { std::io::println("{}", poke(Q { y: 1 })); std::io::println("{}", poke(P { x: 1 })); }"#
);

differential!(
    a_narrow_integer_field_takes_a_literal_in_place,
    ["set"],
    "200 7\n",
    r#"
    struct Pixel { level: u8, id: i64 }
    #[jit(always)]
    fn set(p: Pixel) -> Pixel { p.level = 200; p.id = 7; p }
    fn main() { let p = set(Pixel { level: 1 as u8, id: 0 }); std::io::println("{} {}", p.level, p.id); }"#
);

differential!(
    a_field_of_a_record_and_of_a_tuple_is_assigned,
    ["edit"],
    "5 b 9\n",
    r#"
    #[jit(always)]
    fn edit(n: i64) -> str {
        let r = @{ a: 1, b: "b" };
        r.a = n;
        let t = (1, 2);
        t.1 = 9;
        std::fmt::format("{} {} {}", r.a, r.b, t.1)
    }
    fn main() { std::io::println("{}", edit(5)); }"#
);
