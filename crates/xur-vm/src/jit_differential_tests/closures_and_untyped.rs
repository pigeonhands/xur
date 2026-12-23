//! Closures, untyped callees and parameters, and declared method results.

use super::*;

// ---- closures ---------------------------------------------------------------

differential!(
    closures_with_scalar_and_heap_captures,
    ["main::closure#0", "main::closure#1", "main::closure#2"],
    "19900 40800 500\n",
    r#"
    fn main() {
        let k = 5;
        let scale = 2.5;
        let name = "xur";
        let add = |x: i64| x + k;
        let named = |n: i64| name.len() + n * 2;
        let mul = |y: f64| y * scale;
        let a = 0;
        let b = 0;
        let f = 0.0;
        for i in 0..200 { a = a + add(i) - k; b = b + named(i) - 3 + k; f = f + mul(1.0); }
        std::io::println("{} {} {}", a, b, f);
    }"#
);

differential!(
    a_closure_calling_functions_and_nesting_closures,
    [
        "main::closure#0",
        "main::closure#0::closure#0",
        "twice",
        "apply"
    ],
    "40400\n",
    r#"
    fn twice(x: i64) -> i64 { x * 2 }
    fn apply(f: fn(i64) -> i64, x: i64) -> i64 { f(x) }
    fn main() {
        let k = 3;
        let outer = |x: i64| { let inner = |y: i64| twice(y) + k; apply(inner, x) };
        let t = 0;
        for i in 0..200 { t = t + outer(i); }
        std::io::println("{}", t);
    }"#
);

differential!(
    a_closure_assigning_a_scalar_capture_keeps_it,
    ["main::closure#0"],
    "20100 0\n",
    r#"
    fn main() {
        // Captured by value: `bump` keeps its own `count` across calls, and
        // `main`'s stays 0.
        let count = 0;
        let bump = || { count = count + 1; count };
        let t = 0;
        for i in 0..200 { t = t + bump(); }
        std::io::println("{} {}", t, count);
    }"#
);

differential!(
    closures_assigning_float_and_heap_captures_keep_them,
    ["main::closure#0", "main::closure#1", "main::closure#2"],
    "150 600 300 [297, 298, 299]\n",
    r#"
    fn main() {
        let total = 0.0;
        let log = "";
        let xs = [] as [i64];
        let add = |x: f64| { total = total + x; total };
        let note = |s: str| { log = log + s; log.len() };
        let grow = |x: i64| { xs = xs + [x]; xs };
        let a = 0.0;
        let n = 0;
        let g = [] as [i64];
        for i in 0..300 { a = add(0.5); n = note("ab"); g = grow(i); }
        std::io::println("{} {} {} {}", a, n, g.len(), g[297..]);
    }"#
);

differential!(
    a_closure_assigning_a_capture_on_some_paths,
    ["main::closure#0"],
    "100 200\n",
    r#"
    fn main() {
        // The capture is assigned only on even calls, and returned early on
        // odd ones: every exit keeps the latest value.
        let evens = 0;
        let calls = 0;
        let step = |i: i64| {
            if i % 2 == 1 { return evens; }
            evens = evens + 1;
            evens
        };
        let last = 0;
        for i in 0..200 { last = step(i); calls = calls + 1; }
        std::io::println("{} {}", last, calls);
    }"#
);

differential!(
    a_closure_assigning_a_capture_then_raising,
    ["main::closure#0"],
    "1500 200\n",
    r#"
    fn main() {
        let xs = [10, 20] as [i64];
        let seen = 0;
        let at = |i: i64| { seen = seen + 1; xs[i] };
        let t = 0;
        for i in 0..100 { t = t + at(i % 2); }
        for i in 0..100 { t = t + at(0) - at(1) + 10; }
        std::io::println("{} {}", t, 200);
        at(5);
    }"#
);

differential!(
    a_closure_reused_with_other_capture_types,
    ["make::closure#0"],
    "690 s7 17\n",
    r#"
    fn make(k: _) -> fn(i64) -> str { |x: i64| std::fmt::format("{}{}", k, x) }
    fn main() {
        let ints = make(1);
        let t = 0;
        for i in 0..200 { t = t + ints(i).len(); }
        // The same code with a string capture: the compiled code expects an
        // int, so this call is interpreted.
        let strs = make("s");
        std::io::println("{} {} {}", t, strs(7), ints(7));
    }"#
);

differential!(
    a_compiled_closure_that_raises,
    ["main::closure#0"],
    "3000\n",
    r#"
    fn main() {
        let xs = [10, 20] as [i64];
        let at = |i: i64| xs[i];
        let t = 0;
        for i in 0..200 { t = t + at(i % 2); }
        std::io::println("{}", t);
        std::io::println("{}", at(5));
    }"#
);

differential!(
    closures_called_by_native_code,
    ["main::closure#0"],
    "300 605\n",
    r#"
    fn main() {
        let offset = 7;
        let xs = [] as [i64];
        for i in 0..300 { xs.push(i); }
        let ys = xs.map(|x: i64| x * 2 + offset);
        std::io::println("{} {}", ys.len(), ys[299]);
    }"#
);

// ---- calls to untyped functions that can't compile ---------------------------

differential!(
    an_uncompilable_untyped_callee_is_called_through_the_vm,
    ["main::closure#0"],
    "45150\n",
    r#"
    fn noisy(n: i64) {
        // Can't compile (`as` builds a list), and ends in a match of
        // statements, so its result isn't a `()` literal.
        let xs = [] as [i64];
        xs.push(n);
        match n % 3 {
            0 => { xs.push(0); }
            1 => { xs.push(1); }
            _ => { xs.push(2); }
        }
    }
    fn main() {
        let t = 0;
        let f = |i: i64| { noisy(i); i + 1 };
        for i in 0..300 { t = t + f(i); }
        std::io::println("{}", t);
    }"#
);

differential!(
    an_uncompilable_untyped_callee_used_as_a_number,
    [],
    "4\n",
    r#"
    fn count(n: i64) {
        let xs = [] as [i64];
        for i in 0..n { xs.push(i); }
        xs.len()
    }
    // `count`'s result is held whole, so using it as a number can't compile:
    // `main` falls back rather than guess its type.
    #[jit(always)]
    fn main() {
        let a = count(2);
        std::io::println("{}", a + 2);
    }"#
);

// ---- method results typed by the method's declared return type --------------

differential!(
    a_method_result_takes_its_declared_type,
    ["bump"],
    "1005 2.5\n",
    r#"
    struct G { gold: i64, rate: f64 }
    impl G {
        fn get_gold(self) -> i64 { self.gold }
        fn scaled(self, by: f64) -> f64 { self.rate * by }
        fn report(self, v: i64, f: f64) { std::io::println("{} {}", v, f); }
    }
    #[jit(always)]
    fn bump(g: G) { g.report(g.get_gold() + 1000, g.scaled(2.0) + 0.5); }
    fn main() { bump(G { gold: 5, rate: 1.0 }); }
    "#
);

differential!(
    a_method_on_an_enum_and_one_returning_a_struct,
    ["total"],
    "17\n",
    r#"
    struct P { x: i64, y: i64 }
    enum Shape { Dot(i64), Line(i64, i64) }
    impl Shape {
        fn weight(self) -> i64 { match self { Shape::Dot(w) => w, Shape::Line(a, b) => a + b } }
        fn corner(self) -> P { P { x: self.weight(), y: 2 } }
    }
    #[jit(always)]
    fn total(s: Shape) -> i64 { s.weight() + s.corner().x - s.corner().y + 1 }
    fn main() { std::io::println("{}", total(Shape::Line(3, 6))); }
    "#
);

differential!(
    a_generic_or_unknown_method_result_stays_untyped,
    [],
    "3 5\n",
    r#"
    struct Box2<T> { v: T }
    impl<T> Box2<T> { fn get(self) -> T { self.v } }
    struct Plain { n: i64 }
    impl Plain { fn get(self) { self.n } }
    #[jit(always)]
    fn sum(b: Box2<i64>, p: Plain) -> str {
        std::fmt::format("{} {}", b.get(), p.get())
    }
    fn main() { std::io::println("{}", sum(Box2 { v: 3 }, Plain { n: 5 })); }
    "#
);

// ---- captures typed by their variables' declared types ----------------------

differential!(
    a_closure_calls_methods_on_a_captured_parameter,
    ["draw::closure#0"],
    "20900\n",
    r#"
    struct G { gold: i64 }
    impl G {
        fn get_gold(self) -> i64 { self.gold }
        fn set_gold(self, v: i64) -> G { G { gold: v } }
    }
    fn draw(game: G) -> i64 {
        let total = 0;
        let row = |x: i64| { let g = game.set_gold(game.get_gold() + x); g.gold };
        for i in 0..200 { total = total + row(i); }
        total
    }
    fn main() { std::io::println("{}", draw(G { gold: 5 })); }
    "#
);

differential!(
    nested_closures_see_a_let_declared_capture_type,
    ["main::closure#0", "main::closure#0::closure#0"],
    "61100\n",
    r#"
    struct P { x: i64, y: i64 }
    impl P { fn sum(self) -> i64 { self.x + self.y } }
    fn main() {
        let p: P = P { x: 3, y: 4 };
        let outer = |i: i64| {
            let inner = |j: i64| p.sum() + p.x * j;
            // A dynamic call's result has no static type, so `outer` only
            // passes it on.
            inner(i)
        };
        let t = 0;
        for i in 0..200 { t = t + outer(i); }
        std::io::println("{}", t);
    }
    "#
);

differential!(
    a_capture_no_longer_of_its_declared_type_interprets,
    ["make::closure#0"],
    "20100\n",
    r#"
    struct G { gold: i64 }
    impl G { fn get_gold(self) -> i64 { self.gold } }
    fn make(n: i64) -> fn(i64) -> i64 {
        let g: G = G { gold: n };
        // A declared type isn't checked on assignment.
        if n > 100 { g = "not a G"; }
        |x: i64| g.get_gold() + x
    }
    fn main() {
        let good = make(1);
        let t = 0;
        for i in 0..200 { t = t + good(i); }
        std::io::println("{}", t);
        let bad = make(500);
        std::io::println("{}", bad(1));
    }
    "#
);

// ---- untyped closure parameters, typed by the arguments they get ------------

differential!(
    untyped_callback_parameters_compile,
    [
        "main::closure#0",
        "main::closure#1",
        "main::closure#2",
        "main::closure#3"
    ],
    "150 300 2.5 true\n",
    r#"
    fn main() {
        let xs = [] as [i64];
        for i in 0..300 { xs.push(i); }
        let threshold = 149;
        let evens = xs.filter(|x| x % 2 == 0);
        let above = xs.filter(|x| x > threshold);
        let halves = xs.map(|x| x.to_float() / 2.0);
        let any_big = xs.any(|x| x >= 299);
        std::io::println("{} {} {} {}", evens.len(), above.len() * 2, halves[5], any_big);
    }"#
);

differential!(
    an_untyped_parameter_of_a_struct_resolves_its_methods,
    ["main::closure#0"],
    "44850\n",
    r#"
    struct P { x: i64 }
    impl P { fn twice(self) -> i64 { self.x * 2 } }
    fn main() {
        let ps = [] as [P];
        for i in 0..300 { ps.push(P { x: i }); }
        let total = 0;
        let add = |p| p.twice() + 1;
        for p in ps { total = total + add(p) - 1; }
        std::io::println("{}", total / 2);
    }"#
);

differential!(
    an_untyped_parameter_given_another_type_is_compiled_for_it_too,
    ["main::closure#0"],
    "39800 abab 3\n",
    r#"
    fn main() {
        let f = |x| x + x;
        let t = 0;
        for i in 0..200 { t = t + f(i); }
        // Compiled for an `i64` argument: a string and a float each get a
        // version of their own.
        std::io::println("{} {} {}", t, f("ab"), f(1.5));
    }"#
);

differential!(
    a_capture_from_an_unannotated_let_has_its_value_s_type,
    ["main::closure#0"],
    "20300\n",
    r#"
    struct State { base: i64 }
    impl State {
        fn new() -> State { State { base: 1 } }
        fn offset(self) -> i64 { self.base }
    }
    fn main() {
        // No type written: the capture is typed by the value it holds.
        let state = State::new();
        let f = |x: i64| x + state.offset();
        let t = 0;
        for i in 0..200 { t = t + f(i); }
        std::io::println("{}", t + 200 - 100 * 2 + 200);
    }"#
);

// ---- one closure, several sets of input types ------------------------------

/// How often the JIT reported `outcome` (`compiled`, or `fallback`) for the
/// closure `name` while running `src`.
fn closure_events(src: &str, name: &str, outcome: &str) -> usize {
    run_files(&[("main.xur", src.to_owned())])
        .events
        .iter()
        .filter(|event| event.starts_with(&format!("{name} {outcome}")))
        .count()
}

const SQUARED_AS_INTS_THEN_FLOATS: &str = r#"
    fn main() {
        let square = |x| x * x;
        let ints = 0;
        for i in 0..300 { ints = ints + square(i); }
        let floats = 0.0;
        for i in 0..300 { floats = floats + square(0.5); }
        for i in 0..300 { ints = ints + square(i); }
        std::io::println("{} {}", ints, floats);
    }"#;

differential!(
    a_closure_called_with_two_sets_of_types_runs_compiled_for_both,
    ["main::closure#0"],
    "17910100 75\n",
    SQUARED_AS_INTS_THEN_FLOATS
);

#[test]
fn a_closure_is_compiled_once_for_each_set_of_types() {
    let compiled = closure_events(SQUARED_AS_INTS_THEN_FLOATS, "main::closure#0", "compiled");
    assert_eq!(compiled, 2);
}

const DOUBLED_AS_SIX_TYPES: &str = r#"
    fn main() {
        let double = |x| x + x;
        let n = 0;
        for i in 0..200 { n = n + double(i); }
        let small = 0 as u8;
        for i in 0..200 { small = double(1 as u8); }
        let wide = 0 as u32;
        for i in 0..200 { wide = double(7 as u32); }
        let text = "";
        for i in 0..200 { text = double("ab"); }
        let ratio = 0.0;
        for i in 0..200 { ratio = double(0.25); }
        let short = 0 as u16;
        for i in 0..200 { short = double(300 as u16); }
        std::io::println("{} {} {} {} {} {}", n, small, wide, text, ratio, short);
    }"#;

differential!(
    a_closure_called_with_more_sets_of_types_than_it_has_versions,
    ["main::closure#0"],
    "39800 2 14 abab 0.5 600\n",
    DOUBLED_AS_SIX_TYPES
);

#[test]
fn a_closure_has_a_limited_number_of_versions() {
    let name = "main::closure#0";
    let made = closure_events(DOUBLED_AS_SIX_TYPES, name, "compiled")
        + closure_events(DOUBLED_AS_SIX_TYPES, name, "fallback");
    assert_eq!(made, crate::interp::closure_jit::MAX_CLOSURE_VERSIONS);
}

#[test]
fn types_a_closure_cannot_be_compiled_for_are_tried_once() {
    // A literal above `i64::MAX` keeps the body interpreted, whatever it is
    // called with: one attempt for the integers, none for the later calls.
    let src = r#"
    fn main() {
        let big = |x| if x > 0 { 18446744073709551615 } else { 0 };
        let last = 0;
        for i in 0..400 { last = big(i - 500); }
        std::io::println("{}", last);
    }"#;
    assert_eq!(closure_events(src, "main::closure#0", "fallback"), 1);
    assert_eq!(closure_events(src, "main::closure#0", "compiled"), 0);
}

differential!(
    an_error_in_a_closure_s_second_version_keeps_its_place,
    ["main::closure#0"],
    "50 5\n",
    r#"
    fn main() {
        let into_ten = |x| 10 / x;
        let n = 0;
        for i in 0..200 { n = into_ten(5) + n * 0; }
        let small = 0 as u8;
        for i in 0..200 { small = into_ten(2 as u8); }
        std::io::println("{} {}", n * 25, small);
        std::io::println("{}", into_ten(0 as u8));
    }"#
);
