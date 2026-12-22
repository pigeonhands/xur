//! The core of the language: values, control flow, closures and modules.

use super::*;

#[test]
fn repl_engine_persists_shadows_and_isolates_errors() {
    let vm = repl_vm();

    // A binding, promoted so later lines see it unqualified.
    let (m1, d1) = vm.ingest("<repl:1>", "const x = 5;");
    assert!(d1.is_empty(), "{d1:?}");
    vm.promote(m1);

    // Reads the earlier binding from a *different* module (prelude promotion).
    let (m2, d2) = vm.ingest("<repl:2>", "const y = x + 1;");
    assert!(d2.is_empty(), "{d2:?}");
    vm.promote(m2);
    let y = vm.module_value(m2, "y").expect("y defined");
    assert_eq!(vm.display(&vm.eval_def(y).unwrap()), "6");

    // A function definition, then a call using the earlier binding.
    let (m3, d3) = vm.ingest("<repl:3>", "fn double(n: i64) -> i64 { n * 2 }");
    assert!(d3.is_empty(), "{d3:?}");
    vm.promote(m3);
    let (m4, d4) = vm.ingest("<repl:4>", "const dd = double(x);");
    assert!(d4.is_empty(), "{d4:?}");
    let dd = vm.module_value(m4, "dd").expect("dd defined");
    assert_eq!(vm.display(&vm.eval_def(dd).unwrap()), "10");

    // Shadowing: rebinding x overwrites it for later lines; cached `y` (=6) and
    // `dd` (=10) stay as they were because values don't recompute.
    let (m5, d5) = vm.ingest("<repl:5>", "const x = 9;");
    assert!(d5.is_empty(), "{d5:?}");
    vm.promote(m5);
    let (m6, d6) = vm.ingest("<repl:6>", "const z = x;");
    assert!(d6.is_empty(), "{d6:?}");
    let z = vm.module_value(m6, "z").expect("z defined");
    assert_eq!(vm.display(&vm.eval_def(z).unwrap()), "9");

    // A line with a resolve error is reported and leaves the session usable.
    let (_m7, d7) = vm.ingest("<repl:7>", "const bad = no_such_name;");
    assert!(
        !d7.is_empty(),
        "expected a resolve error for an undefined name"
    );
    let (m8, d8) = vm.ingest("<repl:8>", "const ok = x;");
    assert!(d8.is_empty(), "{d8:?}");
    let ok = vm.module_value(m8, "ok").expect("ok defined");
    assert_eq!(vm.display(&vm.eval_def(ok).unwrap()), "9");
}

#[test]
fn hello_world() {
    assert_eq!(
        run("fn main() { std::io::println(\"Hello, {}!\", \"World\"); }"),
        Ok("Hello, World!\n".into())
    );
}

#[test]
fn a_record_annotation_coerces_a_struct_and_back() {
    // `let r: record = struct` drops the nominal type into an untyped record;
    // `let s: Struct = record` coerces it back. `type_of` proves each step:
    // the struct is `Point`, the record is `record`, the result is `Point`.
    let src = "
        struct Point { x: i64, y: i64 }
        fn main() {
            let p = Point { x: 3, y: 4 };
            let r: record = p;
            std::io::println(\"{} {}\", r, std::any::type_of(r));
            let back: Point = r;
            std::io::println(\"{} {}\", back, std::any::type_of(back));
        }
    ";
    assert_eq!(
        run(src),
        Ok("{ x: 3, y: 4 } record\nPoint { x: 3, y: 4 } Point\n".into())
    );
}

#[test]
fn integers_take_the_type_of_their_position() {
    // An integer adopts the type of the variable, parameter, return, or `as` it
    // flows into — including the distinct `usize`/`isize`. (Unannotated literals
    // stay `i64`; see `the default literal type`.)
    let src = "
        fn param_ty(n: u8) -> type { std::any::type_of(n) }
        fn gives() -> usize { 42 }
        fn main() {
            let a: usize = 5;
            let b: isize = -3;
            let c = 9 as u16;
            std::io::println(\"{} {} {} {} {}\",
                std::any::type_of(a), std::any::type_of(b), std::any::type_of(c),
                std::any::type_of(gives()), param_ty(7));
        }
    ";
    assert_eq!(run(src), Ok("usize isize u16 usize u8\n".into()));
}

#[test]
fn the_default_literal_type_is_i64() {
    let src = "fn main() { std::io::println(\"{}\", std::any::type_of(5)); }";
    assert_eq!(run(src), Ok("i64\n".into()));
}

#[test]
fn an_out_of_range_integer_for_its_type_is_an_error() {
    let err = run("fn main() { let x: u8 = 300; }").unwrap_err();
    assert!(err.contains("expected `u8`"), "{err}");
}

#[test]
fn eprint_goes_to_the_redirected_stderr() {
    let src = "fn main() { std::io::println(\"out\"); std::io::eprintln(\"err {}\", 1); }";
    let registry = Arc::new(xur_std::registry());
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(MemoryFileLoader::new([("main.xur", src)])),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty());
    let (stdout, stderr) = (Output::default(), Output::default());
    let vm = Vm::new(program, registry, Box::new(stdout.clone()));
    vm.set_stderr(Box::new(stderr.clone()));
    vm.run_main().unwrap();
    assert_eq!(*stdout.0.lock().unwrap(), b"out\n");
    assert_eq!(*stderr.0.lock().unwrap(), b"err 1\n");
}

#[test]
fn arithmetic_control_flow_and_recursion() {
    let src = "
        fn fib(n: i64) -> i64 { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }
        fn main() {
            let parity = if 7 % 2 == 0 { \"even\" } else { \"odd\" };
            std::io::println(\"{} {} {}\", fib(15), parity, 1.5 * 2.0);
        }";
    assert_eq!(run(src), Ok("610 odd 3\n".into()));
}

#[test]
fn enums_impls_and_match() {
    let src = "
        enum Shape { Circle(f64) Rect(f64, f64) }
        impl Shape {
            fn area(self) -> f64 { match self { Shape::Circle(r) => 3.0 * r * r, Shape::Rect(w, h) => w * h } }
            fn square(side: f64) -> Self { Shape::Rect(side, side) }
        }
        fn main() {
            let shapes = [Shape::Circle(1.0), Shape::square(2.0)];
            for s in shapes { std::io::println(\"{} {}\", s, s.area()); }
        }";
    assert_eq!(run(src), Ok("Circle(1) 3\nRect(2, 2) 4\n".into()));
}

#[test]
fn if_let_binds_and_runs() {
    let src = "
        fn pick(n: i64) { if n > 0 { Some(n) } else { None } }
        fn main() {
            if let Some(x) = pick(5) { std::io::println(\"got {}\", x); }
            else { std::io::println(\"none\"); }
            if let Some(x) = pick(0) { std::io::println(\"got {}\", x); }
            else { std::io::println(\"none\"); }
            // no else: the body runs only on Some
            if let Some(x) = pick(7) { std::io::println(\"also {}\", x); }
        }";
    assert_eq!(run(src), Ok("got 5\nnone\nalso 7\n".into()));
}

#[test]
fn closures_capture_values() {
    let src = "
        fn apply(f: _, x: i64) -> i64 { f(x) }
        fn main() {
            let offset = 10;
            let shift = |x| { let y = x * 2; y + offset };
            std::io::println(\"{}\", apply(shift, 4));
        }";
    assert_eq!(run(src), Ok("18\n".into()));
}

#[test]
fn lists_are_shared_and_mutable() {
    let src = "
        fn main() {
            let xs = [1, 2, 3];
            let alias = xs;
            alias.push(4);
            xs[0] = 10;
            let total = 0;
            for x in xs { total = total + x; }
            std::io::println(\"{} {} {}\", xs, xs.len(), total);
        }";
    assert_eq!(run(src), Ok("[10, 2, 3, 4] 4 19\n".into()));
}

#[test]
fn results_and_the_try_operator() {
    let src = "
        fn half(n: i64) -> Result<i64, str> { if n % 2 == 0 { Ok(n / 2) } else { Err(\"odd\") } }
        fn quarter(n: i64) -> Result<i64, str> { let h = half(n)?; half(h) }
        fn main() {
            std::io::println(\"{} {}\", quarter(8), quarter(6));
            match \"12\".parse_int() { Ok(n) => std::io::println(\"{}\", n + 1), Err(e) => std::io::println(\"{}\", e) }
        }";
    assert_eq!(run(src), Ok("Ok(2) Err(\"odd\")\n13\n".into()));
}

#[test]
fn loops_break_and_continue() {
    let src = "
        fn main() {
            let found = loop { break 42; };
            let n = 0;
            while true { n = n + 1; if n < 5 { continue; } break; }
            std::io::println(\"{} {}\", found, n);
        }";
    assert_eq!(run(src), Ok("42 5\n".into()));
}

#[test]
fn modules_are_values_and_imports_can_be_dynamic() {
    let files = [
        (
            "main.xur",
            "const math = std::import(\"math.xur\");
             fn main() {
                 let name = \"math.xur\";
                 let modules = [math, std::import(name)];
                 for m in modules { std::io::println(\"{}\", m.add(2, 3)); }
                 std::io::println(\"{}\", math::add(1, 1));
             }",
        ),
        ("math.xur", "pub fn add(a: i64, b: i64) -> i64 { a + b }"),
    ];
    assert_eq!(run_files(&files), Ok("5\n5\n2\n".into()));
}

#[test]
fn type_names_follow_type_arguments() {
    let src = "
        struct Marker;
        fn name_of<T>() -> str { std::any::type_name::<T>() }
        fn main() { std::io::println(\"{} {}\", name_of::<Marker>(), name_of::<u32>()); }";
    assert_eq!(run(src), Ok("Marker u32\n".into()));
}

#[test]
fn runtime_errors() {
    assert_eq!(
        run("fn main() { 1 / 0; }"),
        Err("attempt to divide by zero".into())
    );
    assert_eq!(
        run("fn main() { 1 + 1.0; }"),
        Err("cannot apply `+` to integer and float".into())
    );
    assert_eq!(
        run("fn main() { [1].nope(); }"),
        Err("no method `nope` on `[i64]`".into())
    );
    assert_eq!(
        run("fn f() {}"),
        Err("the program has no `main` function".into())
    );
}
