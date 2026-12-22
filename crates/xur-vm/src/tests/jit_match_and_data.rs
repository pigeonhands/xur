//! Compiled code: `match`, structs, records, `?` and heap results.

use super::*;

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_logical_not() {
    // `!` is a native compare-to-zero on a 0/1 bool; `&&` short-circuits through
    // branches. The whole function compiles.
    let src = "
        #[jit(always)]
        fn neither(a: bool, b: bool) -> bool { !a && !b }
        fn main() {
            std::io::println(\"{} {} {}\",
                neither(false, false), neither(true, false), neither(false, true));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("true false false\n".into()));
    assert!(compiled_fn(&vm, "neither"), "neither should compile");
}

#[cfg(feature = "jit")]
#[test]
fn jit_integer_match_raises_no_match() {
    // A non-exhaustive integer match: a matched value compiles and runs; an
    // unmatched one hits the `NoMatch` terminator, which raises the
    // interpreter's exact message (the JIT and interpreter messages match).
    let jit = "#[jit(always)]
        fn classify(n: i64) -> i64 { match n { 1 => 10, 2 => 20, 3 => 30 } }
        fn main() { std::io::println(\"{}\", classify(ARG)); }";
    let interp = "fn classify(n: i64) -> i64 { match n { 1 => 10, 2 => 20, 3 => 30 } }
        fn main() { std::io::println(\"{}\", classify(ARG)); }";
    // A matched value: compiled, correct.
    let (out, vm) = run_and_vm(&jit.replace("ARG", "2"));
    assert_eq!(out, Ok("20\n".into()));
    assert!(compiled_fn(&vm, "classify"), "classify should compile");
    // An unmatched value: the compiled NoMatch raises exactly as the
    // interpreter does.
    let miss = jit.replace("ARG", "9");
    assert!(run(&miss).is_err());
    assert_eq!(run(&miss), run(&interp.replace("ARG", "9")));
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_unreachable_tail() {
    // Both arms of the `if` return, so the merge block is an `Unreachable` tail.
    // The JIT compiles it (a raise it never reaches) instead of bailing.
    let src = "
        #[jit(always)]
        fn sign(n: i64) -> i64 { if n > 0 { return 1; } else { return 0 - 1; } }
        fn main() { std::io::println(\"{} {}\", sign(0 - 5), sign(7)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("-1 1\n".into()));
    assert!(compiled_fn(&vm, "sign"), "sign should compile");
}

#[test]
fn jit_example_match_tests_runs() {
    let src = include_str!("../../../../example/jit/match_tests.xur");
    assert_eq!(run(src), Ok("2\n0\n1\n0\n1\n".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_pattern_predicates() {
    // `IsCtor` (enum variant), `IsList` (length), `IsRecord` (struct type):
    // predicates over a heap receiver, each a native bool via a trampoline. The
    // matched values are built by the interpreter and passed in as heap params.
    let src = "
        enum Light { Red Yellow Green }
        struct Point { x: i64 y: i64 }
        #[jit(always)] fn go(l: Light) -> i64 {
            match l { Light::Red => 0, Light::Yellow => 1, Light::Green => 2 }
        }
        #[jit(always)] fn is_empty(xs: [i64]) -> i64 { match xs { [] => 1, _ => 0 } }
        #[jit(always)] fn is_point(p: Point) -> i64 { match p { Point { .. } => 1 } }
        fn main() {
            std::io::println(\"{} {} {} {}\",
                go(Light::Green), go(Light::Red), is_empty([]), is_point(Point { x: 1, y: 2 }));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("2 0 1 1\n".into()));
    assert!(compiled_fn(&vm, "go"), "go (IsCtor) should compile");
    assert!(
        compiled_fn(&vm, "is_empty"),
        "is_empty (IsList) should compile"
    );
    assert!(
        compiled_fn(&vm, "is_point"),
        "is_point (IsRecord) should compile"
    );
}

#[test]
fn jit_example_match_destructure_runs() {
    let src = include_str!("../../../../example/jit/match_destructure.xur");
    assert_eq!(run(src), Ok("3\n12\n7\n5\n99\n".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_match_with_binding() {
    // `Project` lets a matched value be destructured: an enum-match binding the
    // variant fields, a tuple destructuring `let`, and a list head pattern all
    // compile. The matched values are built by the interpreter and passed in.
    let src = "
        enum Shape { Circle(f64) Rect(f64, f64) }
        #[jit(always)] fn area(s: Shape) -> f64 {
            match s { Shape::Circle(r) => 3.0 * r * r, Shape::Rect(w, h) => w * h }
        }
        #[jit(always)] fn diff(pair: (i64, i64)) -> i64 { let (a, b) = pair; a - b }
        #[jit(always)] fn head_or(xs: [i64], fallback: i64) -> i64 {
            match xs { [first, ..] => first, [] => fallback }
        }
        fn main() {
            std::io::println(\"{} {} {} {} {}\",
                area(Shape::Circle(1.0)), area(Shape::Rect(3.0, 4.0)),
                diff((10, 3)), head_or([5, 6, 7], 0), head_or([], 99));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("3 12 7 5 99\n".into()));
    assert!(
        compiled_fn(&vm, "area"),
        "area (IsCtor + Project) should compile"
    );
    assert!(
        compiled_fn(&vm, "diff"),
        "diff (tuple Project) should compile"
    );
    assert!(
        compiled_fn(&vm, "head_or"),
        "head_or (list Project) should compile"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_projects_heap_element() {
    // A projection whose element is itself an owned heap value (a `str` tuple
    // element): `project_heap` clones it into an owned spill slot, then it is
    // returned (heap return) or used (its `len`).
    let src = "
        #[jit(always)] fn first_name(pair: (str, i64)) -> str { let (n, _a) = pair; n }
        #[jit(always)] fn first_len(pair: (str, i64)) -> i64 { let (n, _a) = pair; n.len() }
        fn main() {
            std::io::println(\"{} {}\", first_name((\"ada\", 36)), first_len((\"grace\", 45)));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("ada 5\n".into()));
    assert!(
        compiled_fn(&vm, "first_name"),
        "first_name (heap Project + heap return) should compile"
    );
    assert!(
        compiled_fn(&vm, "first_len"),
        "first_len (heap Project) should compile"
    );
}

#[test]
fn jit_example_adt_build_runs() {
    let src = include_str!("../../../../example/jit/adt_build.xur");
    assert_eq!(run(src), Ok("Rect(3, 3)\nCircle(6)\nRect(5, 10)\n".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_adt_construction() {
    // Building an ADT value: from native args (`make_square`) and from a
    // matched-and-bound shape (`scale`), both returned as owned heap values.
    let src = "
        enum Shape { Circle(f64) Rect(f64, f64) }
        #[jit(always)] fn make_square(side: f64) -> Shape { Shape::Rect(side, side) }
        #[jit(always)] fn scale(s: Shape, k: f64) -> Shape {
            match s { Shape::Circle(r) => Shape::Circle(r * k), Shape::Rect(w, h) => Shape::Rect(w * k, h * k) }
        }
        fn main() {
            std::io::println(\"{} {} {}\",
                make_square(3.0), scale(Shape::Circle(2.0), 3.0), scale(Shape::Rect(1.0, 2.0), 5.0));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("Rect(3, 3) Circle(6) Rect(5, 10)\n".into()));
    assert!(
        compiled_fn(&vm, "make_square"),
        "make_square should compile"
    );
    assert!(compiled_fn(&vm, "scale"), "scale should compile");
}

#[cfg(feature = "jit")]
#[test]
fn jit_constructs_adt_with_projected_field() {
    // Reconstructing a variant whose field is a projected value combined with an
    // untyped literal (`Code(n + 1)`). The field has no native type from the
    // expression alone; seeding it from the constructor's declared field type is
    // what lets `n` infer as i64 rather than being misclassified as heap. The
    // str variant exercises a heap field. JIT must match the interpreter.
    let jit = "enum Msg { Text(str) Code(i64) }
        #[jit(always)] fn relabel(m: Msg) -> Msg {
            match m { Msg::Text(t) => Msg::Text(t), Msg::Code(n) => Msg::Code(n + 1) }
        }
        fn main() {
            std::io::println(\"{} {}\", relabel(Msg::Text(\"keep\")), relabel(Msg::Code(41)));
        }";
    let interp = jit.replace("#[jit(always)] ", "");
    let (out, vm) = run_and_vm(jit);
    assert_eq!(out, Ok("Text(\"keep\") Code(42)\n".into()));
    assert!(compiled_fn(&vm, "relabel"), "relabel should compile");
    assert_eq!(run(jit), run(&interp));
}

#[test]
fn jit_example_record_build_runs() {
    let src = include_str!("../../../../example/jit/record_build.xur");
    assert_eq!(
        run(src),
        Ok("{ value: 5, next: 6 }\n4096 16\n4096\n".into())
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_record_lit() {
    // An anonymous record `@{…}`: the field names are marshalled as a parallel
    // array next to the value cells. The `next` field is a projected-free
    // computed value, exercising native field inference inside a record.
    let src = "
        #[jit(always)] fn pair(n: i64) -> record { @{ lo: n, hi: n * 2 } }
        fn main() { std::io::println(\"{}\", pair(7)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("{ lo: 7, hi: 14 }\n".into()));
    assert!(compiled_fn(&vm, "pair"), "pair (RecordLit) should compile");
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_native_record() {
    // A native-typed record, both shapes the `Record` instruction takes: named
    // fields of a reflected struct (null-less `names` array) and a positional
    // tuple variant of a reflected enum (null `names`). The VM checks the fields
    // against the Rust shape; JIT must match the interpreter.
    let jit = "use std::re::{ExportLocation, pe::ImageDataDirectory};
        #[jit(always)] fn dir(va: i64) -> ImageDataDirectory {
            ImageDataDirectory { size: 16, virtual_address: va }
        }
        #[jit(always)] fn export(a: i64) -> ExportLocation { ExportLocation::Address(a) }
        fn main() {
            std::io::println(\"{} {}\", dir(4096).virtual_address, export(0x20).0);
        }";
    let interp = jit.replace("#[jit(always)] ", "");
    let (out, vm) = run_and_vm(jit);
    assert_eq!(out, Ok("4096 32\n".into()));
    assert!(compiled_fn(&vm, "dir"), "dir (named Record) should compile");
    assert!(
        compiled_fn(&vm, "export"),
        "export (positional Record) should compile"
    );
    assert_eq!(run(jit), run(&interp));
}

#[test]
fn jit_example_try_operator_runs() {
    let src = include_str!("../../../../example/jit/try_operator.xur");
    assert_eq!(
        run(src),
        Ok("Ok(42)\nOverflow\nGot(\"go!\")\nMissing\n".into())
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_try_operator() {
    // `?` compiled both ways: `bump`'s payload is a native i64 (the `Ok` field
    // type seeds the `?`-inner), `shout`'s is an owned string. Each `?` either
    // unwraps the payload or early-returns the other variant (`TryReturn`).
    let jit = "#[try(unwrap = \"Ok\")] enum Count { Ok(i64) Overflow }
        #[jit(always)] fn bump(c: Count) -> Count { let n = c?; Count::Ok(n + 1) }
        #[try(unwrap = \"Got\")] enum Load { Got(str) Missing }
        #[jit(always)] fn shout(l: Load) -> Load { let s = l?; Load::Got(s + \"!\") }
        fn main() {
            let io = std::io;
            io::println(\"{} {} {} {}\",
                bump(Count::Ok(41)), bump(Count::Overflow), shout(Load::Got(\"go\")), shout(Load::Missing));
        }";
    let interp = jit.replace("#[jit(always)] ", "");
    let (out, vm) = run_and_vm(jit);
    assert_eq!(out, Ok("Ok(42) Overflow Got(\"go!\") Missing\n".into()));
    assert!(compiled_fn(&vm, "bump"), "bump (native `?`) should compile");
    assert!(compiled_fn(&vm, "shout"), "shout (heap `?`) should compile");
    assert_eq!(run(jit), run(&interp));
}

#[cfg(feature = "jit")]
#[test]
fn jit_try_return_records_the_same_trace_as_the_interpreter() {
    // A `?` that early-returns out of *compiled* code must record its source
    // location exactly as the interpreter does, so the error trace is identical
    // whether or not the function was JIT-compiled. `step` is `#[jit(always)]`
    // and its `?`-inner is a heap string (so it compiles); the error propagates
    // through its compiled `TryReturn` and then main's interpreted `?`.
    let src = "#[jit(always)] fn step(r: Result<str, str>) -> Result<str, str> {
            let s = r?;
            Ok(s + \"!\")
        }
        fn main() -> Result<(), str> { step(Err(\"boom\"))?; Ok(()) }";
    let registry = Arc::new(xur_std::registry());
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(MemoryFileLoader::new([("main.xur", src)])),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:?}");
    let vm = Vm::new(program, registry, Box::new(Output::default()));
    vm.set_tracing(true);
    let error = vm.run_main().unwrap_err();
    assert!(compiled_fn(&vm, "step"), "step should compile");
    assert_eq!(error.message(), "main returned an error: boom");
    // Innermost `?` first: the one inside compiled `step`, then main's.
    assert_eq!(error.notes().len(), 2, "{:?}", error.notes());
    assert!(
        error.notes().iter().all(|note| note.contains("`?`")),
        "{:?}",
        error.notes()
    );
    // The first note comes from the compiled `TryReturn` in `step` (line 2); it
    // must name `step`'s `?`, proving the compiled path recorded the span.
    assert!(
        error.notes()[0].contains("main.xur:2:"),
        "compiled `?` note should point into `step`: {:?}",
        error.notes()
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_numeric_intrinsics() {
    // `to_float` + the native float ops, all compiled.
    let src = "
        #[jit(always)]
        fn go(n: i64, x: f64) -> f64 {
            n.to_float() + x.sqrt() + x.floor() + x.ceil() + x.abs()
        }
        fn main() { let neg = 0.0 - 4.0; std::io::println(\"{}\", go(2, 9.0) + neg.abs()); }";
    // 2 + 3 + 9 + 9 + 9 (+ |-4| = 4) = 36
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("36\n".into()));
    assert!(any_compiled(&vm), "go should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_heap_method_calls() {
    // A heap receiver (`s`) and heap arg (`needle`) passed to method dispatch
    // through the VM, with native (bool/int) results — all compiled. The result
    // types are inferred from use (`contains` -> the `if` condition -> bool;
    // `len` -> the i64 return).
    let src = "
        #[jit(always)]
        fn describe(s: str, needle: str) -> i64 {
            if s.contains(needle) { s.len() } else { 0 }
        }
        fn main() {
            std::io::println(\"{} {}\", describe(\"hello\", \"ell\"), describe(\"hi\", \"zz\"));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("5 0\n".into()));
    assert!(
        any_compiled(&vm),
        "describe should have run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_native_receiver_methods() {
    // `i64::min`/`max` aren't inline intrinsics, so they dispatch through the
    // same method trampoline (native receiver, native args/result).
    let src = "
        #[jit(always)]
        fn f(a: i64, b: i64) -> i64 { a.min(b) + a.max(b) }
        fn main() { std::io::println(\"{}\", f(3, 8)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("11\n".into())); // 3 + 8
    assert!(any_compiled(&vm), "f should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_heap_result_chain() {
    // Owned heap results and chaining: `to_upper()`/`trim()` return owned heap
    // temporaries (in the spill area), consumed by a further method; a string
    // literal is an owned heap temp too. All compiled, native (int/bool) final
    // results.
    let src = "
        #[jit(always)]
        fn upper_len(s: str) -> i64 { s.to_upper().len() }
        #[jit(always)]
        fn shouts(s: str) -> bool { s.to_upper().contains(\"HELLO\") }
        #[jit(always)]
        fn trimmed(s: str) -> i64 { s.trim().len() }
        fn main() {
            std::io::println(\"{} {} {} {}\",
                upper_len(\"hello\"), shouts(\"hello world\"), shouts(\"bye\"), trimmed(\"  hi  \"));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("5 true false 2\n".into()));
    assert!(
        any_compiled(&vm),
        "the heap-chain functions should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_heap_temp_reassigned_in_a_loop() {
    // An owned heap temporary reassigned every iteration reuses one spill slot,
    // so the store must drop the previous value (no leak, no double free), and
    // the final live value is dropped on the normal return.
    let src = "
        #[jit(always)]
        fn acc(s: str, n: i64) -> i64 {
            let total = 0;
            let i = 0;
            while i < n {
                let u = s.to_upper();
                total = total + u.len();
                i = i + 1;
            }
            total
        }
        fn main() { std::io::println(\"{}\", acc(\"abc\", 1000)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("3000\n".into())); // 1000 * len("ABC")
    assert!(any_compiled(&vm));
}

#[cfg(feature = "jit")]
#[test]
fn jit_heap_result_raise_matches_interpreter() {
    // A live owned-heap temporary (`u`) exists when the function raises; the
    // raise exit path must drop it and surface the interpreter's exact error.
    let min = "#[jit(always)]
        fn f(s: str, d: i64) -> i64 { let u = s.to_upper(); u.len() / d }
        fn main() { std::io::println(\"{}\", f(\"hello\", 0)); }";
    let jit_err = run(min).unwrap_err();
    let interp = "fn f(s: str, d: i64) -> i64 { let u = s.to_upper(); u.len() / d }
        fn main() { std::io::println(\"{}\", f(\"hello\", 0)); }";
    assert_eq!(Err(jit_err), run(interp));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_heap_returns() {
    // A function that *returns* a heap `Value` (`-> str`) is compiled: the inner
    // clones the returned register into the result slot and the wrapper skips
    // boxing. Covers an owned-slot return (`to_upper()` / a chain), a
    // borrowed-param return (`s`), and a string-literal return.
    let src = "
        #[jit(always)]
        fn shout(s: str) -> str { s.to_upper() }
        #[jit(always)]
        fn echo(s: str) -> str { s }
        #[jit(always)]
        fn trimmed(s: str) -> str { s.trim() }
        #[jit(always)]
        fn chain(s: str) -> str { s.to_upper().trim() }
        #[jit(always)]
        fn greeting() -> str { \"hi\" }
        fn main() {
            std::io::println(\"{} {} [{}] [{}] {}\",
                shout(\"hi\"), echo(\"ok\"), trimmed(\"  x  \"), chain(\"  hi  \"), greeting());
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("HI ok [x] [HI] hi\n".into()));
    assert!(
        any_compiled(&vm),
        "the heap-returning functions should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_heap_return_raise_matches_interpreter() {
    // A heap-returning function that raises *before* its return, with a live
    // owned-heap temporary (`u`): the raise exit path must drop it (no leak, no
    // double free — the returned-value clone never happened) and surface the
    // interpreter's exact error.
    let min = "#[jit(always)]
        fn f(s: str, d: i64) -> str { let u = s.to_upper(); let n = 10 / d; u }
        fn main() { std::io::println(\"{}\", f(\"hello\", 0)); }";
    let jit_err = run(min).unwrap_err();
    let interp = "fn f(s: str, d: i64) -> str { let u = s.to_upper(); let n = 10 / d; u }
        fn main() { std::io::println(\"{}\", f(\"hello\", 0)); }";
    assert_eq!(Err(jit_err), run(interp));
}
