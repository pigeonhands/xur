//! Method dispatch caches, register frames and field instructions.

use super::*;

#[test]
fn one_method_call_site_dispatches_on_each_receiver_type() {
    // The same `x.size()` call site sees several receiver types in turn, so
    // each one must get its own target, both the first time and once cached.
    let src = "
        struct Bag { n: i64 }
        struct Pair { a: i64, b: i64 }
        enum Shape { Circle(i64)  Square(i64) }
        impl Bag { fn size(self) -> i64 { self.n } }
        impl Pair { fn size(self) -> i64 { self.a + self.b } }
        impl Shape {
            fn size(self) -> i64 {
                match self {
                    Shape::Circle(r) => r * 3,
                    Shape::Square(s) => s * s,
                }
            }
        }
        fn main() {
            let things = [Bag { n: 1 }, Pair { a: 2, b: 3 }, Shape::Circle(2), Shape::Square(4)];
            let round = 0;
            while round < 3 {
                let out = [];
                for x in things { out.push(x.size()); }
                std::io::println(\"{}\", out);
                round = round + 1;
            }
            let words = [\"ab\", \"cde\"];
            std::io::println(\"{} {}\", words.len(), words[1].len());
        }";
    let line = "[1, 5, 6, 16]\n";
    assert_eq!(run(src), Ok(format!("{line}{line}{line}2 3\n")));
}

#[test]
fn a_missing_method_still_fails_after_other_types_are_cached() {
    let src = "
        struct A { n: i64 }
        struct B { n: i64 }
        impl A { fn get(self) -> i64 { self.n } }
        fn main() {
            let a = A { n: 1 };
            a.get();
            a.get();
            let b = B { n: 2 };
            b.get();
        }";
    let error = run(src).unwrap_err();
    assert!(error.contains("no method `get`"), "{error}");
}

#[test]
fn a_returning_function_drops_its_values() {
    use facet::Facet;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static DROPPED: AtomicUsize = AtomicUsize::new(0);

    /// Counts a drop when the last clone of a token goes away.
    struct Flag;
    impl Drop for Flag {
        fn drop(&mut self) {
            DROPPED.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[derive(Facet, Clone)]
    #[facet(opaque)]
    // The flag is held only for its drop.
    struct Token(#[allow(dead_code)] Arc<Flag>);

    impl std::fmt::Display for Token {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "Token")
        }
    }

    let registry = Arc::new(xur_std::registry());
    {
        let mut m = registry.module("drops");
        m.ty_named::<Token>("Token");
        m.function("token", || -> Token { Token(Arc::new(Flag)) });
        m.function("dropped", || -> i64 {
            DROPPED.load(Ordering::SeqCst) as i64
        });
    }

    // The token is dropped when `hold` returns: the native `dropped()` call
    // right after sees it, with no other xur call in between to reuse the
    // returned frame.
    let src = r#"
        use std::assert;
        use drops;
        fn hold() -> i64 {
            let token = drops::token();
            drops::dropped()
        }
        fn main() {
            assert::is_eq(hold(), 0);
            assert::is_eq(drops::dropped(), 1);
        }
    "#;
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:#?}");
    let vm = Vm::new(program, registry, Box::new(Output::default()));
    vm.run_main().map_err(|e| e.into_message()).unwrap();
}

#[test]
fn a_closure_returning_its_captured_variable_keeps_it() {
    // `return count` returns the capture itself; it is still written back to
    // the closure, so the next call sees the updated value.
    let src = "
        fn main() {
            let count = 0;
            let bump = || { count = count + 1; count };
            let a = bump();
            let b = bump();
            let c = bump();
            std::io::println(\"{} {} {}\", a, b, c);
        }";
    assert_eq!(run(src), Ok("1 2 3\n".into()));
}

#[test]
fn a_type_argument_checks_the_fields_of_its_parameter() {
    let ok = run(
        "struct Game { gold: i64 }
         struct W<T> { v: T, n: i64 }
         fn f(o: Option<Game>) -> i64 { match o { Some(g) => g.gold, None => 0 } }
         fn w(x: W<u8>) -> u8 { x.v }
         fn main() {
             std::io::println(\"{} {} {}\", f(Some(Game { gold: 3 })), f(None), w(W { v: 7, n: 1 }));
         }",
    );
    assert_eq!(ok, Ok("3 0 7\n".to_string()));
    let err = run("struct Game { gold: i64 }
         fn f(o: Option<Game>) -> i64 { 0 }
         fn main() { f(Some(5)); }")
    .unwrap_err();
    assert!(err.contains("expected `Option<Game>`"), "{err}");
}

#[test]
fn an_integer_literal_takes_the_type_it_meets() {
    let src = r#"
        use std::assert;
        use std::any;
        fn bump(x: u8) -> u8 { x + 1 }
        fn bump_via_let(x: u8) -> u8 { let y = x + 1; y }
        fn main() {
            // Returned directly or through a `let`, x + 1 is u8 arithmetic.
            assert::is_eq(bump(255), 0);
            assert::is_eq(bump_via_let(255), 0);
            // Two literals stay untyped (reading as i64) until a type check.
            let a = 1 + 2;
            assert::is_eq(i64, any::type_of(a));
            let b: u16 = a * 1000;
            assert::is_eq(u16, any::type_of(b));
            assert::is_eq(i64, any::type_of(-5));
            // Untyped overflow wraps like i64.
            assert::is_eq(9223372036854775807 + 1, -9223372036854775807 - 1);
            // A literal finds the same map key as a typed integer.
            let m = #{1: "one"};
            let k: u8 = 1;
            assert::is_eq(m[k], "one");
        }
    "#;
    assert_eq!(run(src), Ok(String::new()));
}

#[test]
fn an_integer_literal_that_does_not_fit_its_operand_raises() {
    let src = "fn f(x: u8) -> u8 { x + 300 } fn main() { f(1); }";
    let err = run(src).unwrap_err();
    assert!(err.contains("expected `u8`, found 300"), "{err}");
}

// Frames run in windows of one register stack; these exercise its edges.

#[test]
fn deep_recursion_crosses_register_stack_chunks() {
    // Each frame holds a few dozen registers, so 400 levels span several
    // 4096-register chunks; every caller's registers must survive its callees.
    let out = run(r#"
        fn down(n: i64, tag: str) -> i64 {
            let a = n + 1; let b = a * 2; let c = b - a; let d = c + n;
            let s = tag + "!";
            if n == 0 { return s.len(); }
            let below = down(n - 1, tag);
            below + d - c
        }
        fn main() { std::io::println("{}", down(400, "x")); }
    "#)
    .unwrap();
    assert_eq!(out.trim(), "80202");
}

#[test]
fn a_closure_mutating_a_capture_in_a_loop() {
    let out = run(r#"
        fn main() {
            let total = 0;
            // The closure keeps its own copy of `total` between calls.
            let add = |x| { total = total + x; total };
            let i = 0;
            let last = 0;
            while i < 10 { last = add(i); i = i + 1; }
            std::io::println("{}", last);
        }
    "#)
    .unwrap();
    assert_eq!(out.trim(), "45");
}

#[test]
fn a_native_callback_recursing_into_the_vm() {
    // `map` calls back into the VM, which recurses and maps again.
    let out = run(r#"
        fn depth(n: i64) -> i64 {
            if n == 0 { return 0; }
            [n].map(|x| depth(x - 1) + 1)[0]
        }
        fn main() { std::io::println("{}", depth(50)); }
    "#)
    .unwrap();
    assert_eq!(out.trim(), "50");
}

#[test]
fn an_error_deep_in_calls_leaves_the_caller_running() {
    // An error raised many frames down unwinds through every window; calls
    // made afterwards still find their registers intact.
    let out = run(r#"
        fn fail(n: i64) -> Result<i64> {
            if n == 0 { return Err("bottom"); }
            let r = fail(n - 1)?;
            Ok(r + 1)
        }
        fn main() {
            let kept = "kept";
            let r = fail(30);
            let again = fail(5);
            std::io::println("{} {} {}", r.is_err(), again.is_err(), kept);
        }
    "#)
    .unwrap();
    assert_eq!(out.trim(), "true true kept");
}

// Folded bytecode (results written straight into variables) runs the same.
#[test]
fn folded_assignments_keep_their_meaning() {
    let out = run(r#"
        fn main() {
            let s = 0; let i = 0;
            while i < 5 { s = s + i; i = i + 1; }
            let a = 1; let b = 2;
            let t = a; a = b; b = t;
            let x = 3; x = x * x + x;
            std::io::println("{} {} {} {}", s, a, b, x);
        }
    "#)
    .unwrap();
    assert_eq!(out.trim(), "10 2 1 12");
}

#[test]
fn parameter_and_result_checks_still_retag_and_reject() {
    let out = run(r#"
        fn small(x: u8) -> u8 { x }
        fn same(x: i64) -> i64 { x + 1 }
        fn main() {
            let a = small(200);
            let b = same(41);
            std::io::println("{} {}", a, b);
        }
    "#)
    .unwrap();
    assert_eq!(out.trim(), "200 42");
    let err = run(r#"
        fn same(x: i64) -> i64 { x }
        fn main() { same(true); }
    "#)
    .unwrap_err();
    assert!(err.contains("expected `i64`"), "{err}");
    let err = run(r#"
        fn small(x: u8) -> u8 { x }
        fn main() { small(300); }
    "#)
    .unwrap_err();
    assert!(err.contains("expected `u8`"), "{err}");
}

#[test]
fn methods_take_their_arguments_from_the_callers_registers() {
    let out = run(r#"
        struct Acc { base: i64 }
        impl Acc {
            fn get(self) -> i64 { self.base }
            fn add(self, a: i64) -> i64 { self.base + a }
            fn sum3(self, a: i64, b: i64, c: i64) -> i64 { self.base + a + b + c }
            fn bumped(self) -> i64 { self.base = self.base + 100; self.base }
            fn same<T>(self, x: T) -> T { x }
        }
        fn main() {
            let acc = Acc { base: 1 };
            let total = 0;
            let i = 0;
            while i < 3 {
                total = total + acc.get() + acc.add(i) + acc.sum3(i, 2, 3);
                i = i + 1;
            }
            let bumped = acc.bumped();
            let xs = [1, 2, 3];
            let scaled = xs.map(|x| acc.add(x));
            xs.push(4);
            std::io::println("{} {} {} {} {} {}", total, bumped, acc.base, scaled, xs.len(), acc.same::<i64>(9));
        }
    "#)
    .unwrap();
    // get: 1+1+1; add: 1+2+3; sum3: (1+0+5)+(1+1+5)+(1+2+5)
    assert_eq!(out.trim(), "30 101 1 [2, 3, 4] 4 9");
}

#[test]
fn an_error_inside_a_native_method_callback_reaches_the_caller() {
    let err = run(r#"
        struct Div { by: i64 }
        impl Div { fn apply(self, x: i64) -> i64 { x / self.by } }
        fn main() {
            let d = Div { by: 0 };
            let xs = [1, 2];
            std::io::println("{}", xs.map(|x| d.apply(x)));
        }
    "#)
    .unwrap_err();
    assert!(err.contains("zero"), "{err}");
}

#[test]
fn field_sets_on_alternating_structs_still_coerce_and_reject() {
    let out = run(r#"
        struct A { x: i64, small: u8 }
        struct B { u: i64, name: str }
        fn main() {
            let a = A { x: 0, small: 1 };
            let b = B { u: 0, name: "b" };
            let i = 0;
            while i < 20 {
                a.x = a.x + 1;
                b.u = b.u + 2;
                a.small = 7;
                b.name = "n";
                i = i + 1;
            }
            let k: u8 = 7;
            std::io::println("{} {} {} {} {}", a.x, b.u, a.small, b.name, a.small == k);
        }
    "#)
    .unwrap();
    assert_eq!(out.trim(), "20 40 7 n true");
    let err = run(r#"
        struct A { x: i64 }
        struct B { u: i64 }
        fn main() {
            let a = A { x: 0 };
            let b = B { u: 0 };
            a.x = 1;
            b.u = 2;
            a.x = "no";
        }
    "#)
    .unwrap_err();
    assert!(err.contains("expected `i64`"), "{err}");
    let err = run(r#"
        struct A { small: u8 }
        struct B { u: i64 }
        fn main() {
            let a = A { small: 0 };
            let b = B { u: 0 };
            b.u = 2;
            a.small = 300;
        }
    "#)
    .unwrap_err();
    assert!(err.contains("expected `u8`"), "{err}");
}

#[test]
fn one_field_instruction_reads_and_writes_structs_of_different_layouts() {
    // `read` and `bump` each run one `Field`/`SetField` instruction on an `A`
    // (x at index 0) and a `B` (x at index 2) in turn, so each cached index
    // must be checked against the value's type before use.
    let out = run(r#"
        struct A { x: i64, y: i64 }
        struct B { y: i64, z: i64, x: i64 }
        fn read<T>(p: T) -> i64 { p.x }
        fn bump<T>(p: T) -> T { p.x = p.x + 1; p }
        fn main() {
            let a = A { x: 1, y: 2 };
            let b = B { y: 3, z: 4, x: 5 };
            let total = 0;
            let i = 0;
            while i < 4 {
                total = total + read(a) + read(b);
                a = bump(a);
                b = bump(b);
                i = i + 1;
            }
            std::io::println("{} {} {} {} {}", total, a.x, a.y, b.x, b.z);
        }
    "#)
    .unwrap();
    // read(a): 1+2+3+4; read(b): 5+6+7+8
    assert_eq!(out.trim(), "36 5 2 9 4");
}

#[test]
fn a_field_instruction_still_reads_records_and_reports_missing_fields() {
    let out = run(r#"
        struct A { x: i64 }
        fn first<T>(p: T) -> i64 { p.x }
        fn main() {
            let r: record = A { x: 7 };
            let parts = [first(A { x: 1 }), first(r), first(A { x: 2 })];
            let t = (8, 9);
            std::io::println("{} {}", parts, t.1);
        }
    "#)
    .unwrap();
    assert_eq!(out.trim(), "[1, 7, 2] 9");
    let err = run(r#"
        struct A { x: i64 }
        struct B { y: i64 }
        fn first<T>(p: T) -> i64 { p.x }
        fn main() { first(A { x: 1 }); first(B { y: 2 }); }
    "#)
    .unwrap_err();
    assert!(err.contains("no field `x`"), "{err}");
}

#[test]
fn typed_parameters_still_tell_structs_and_enum_variants_apart() {
    let out = run(r#"
        struct P { x: i64 }
        enum Shape { Dot, Line(i64) }
        fn px(p: P) -> i64 { p.x }
        fn len(s: Shape) -> i64 { match s { Shape::Dot => 0, Shape::Line(n) => n } }
        fn main() {
            std::io::println("{} {} {}", px(P { x: 3 }), len(Shape::Dot), len(Shape::Line(4)));
        }
    "#)
    .unwrap();
    assert_eq!(out.trim(), "3 0 4");
    let err = run(r#"
        struct P { x: i64 }
        struct Q { x: i64 }
        fn px(p: P) -> i64 { p.x }
        fn main() { px(Q { x: 1 }); }
    "#)
    .unwrap_err();
    assert!(err.contains("expected `P`"), "{err}");
}
