//! Compiled code: what gets compiled, numbers, calls and floats.

use super::*;

#[cfg(feature = "jit")]
#[test]
fn jit_always_still_produces_the_right_answer() {
    // `#[jit(always)]` must never change a program's result. (fib is now
    // compiled, including the recursion; this pins the value regardless.)
    let src = "
        #[jit(always)]
        fn fib(n: i64) -> i64 { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }
        fn main() { std::io::println(\"{}\", fib(10)); }";
    assert_eq!(run(src), Ok("55\n".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_events_report_compiled_functions() {
    // With a sink installed, the JIT reports what it compiled, by name.
    let events = jit_events(
        "
        #[jit(always)]
        fn poly(x: i64) -> i64 { x * x + 3 * x - 1 }
        fn main() { std::io::println(\"{}\", poly(5)); }",
    );
    assert!(
        events.iter().any(|e| e == "poly compiled"),
        "expected a `poly compiled` event, got {events:?}"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_fallback_events_say_why() {
    // A fallback names the function once and gives the reason, not a repeat
    // of the name.
    let events = jit_events(
        "
        #[jit(always)]
        fn bump<T>(x: T) -> i64 { x + 1 }
        fn main() { std::io::println(\"{}\", bump(1)); }",
    );
    assert!(
        events
            .iter()
            .any(|e| e.starts_with("bump fallback: register r")
                && e.ends_with("is used as both a heap value and i64")),
        "expected a reasoned `bump` fallback, got {events:?}"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_a_native_function_call() {
    // `std::fmt::format` is a `Def` of a native function, then a dynamic call.
    let src = "
        #[jit(always)]
        fn show(x: i64) -> str { std::fmt::format(\"<{}>\", x) }
        fn main() { std::io::println(\"{}\", show(7)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("<7>\n".into()));
    assert!(any_compiled(&vm), "show should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_a_numeric_constant() {
    // A `Def` of an i64 constant used natively unboxes to a native i64.
    let src = "
        const LIMIT: i64 = 10;
        #[jit(always)]
        fn over(x: i64) -> bool { x > LIMIT }
        fn main() { std::io::println(\"{} {}\", over(11), over(3)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("true false\n".into()));
    assert!(any_compiled(&vm), "over should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_function_and_constructor_values() {
    // A Xur function and a tuple-struct constructor, each loaded as a value
    // and called through it.
    let src = "
        struct Point(i64, i64);
        fn double(x: i64) -> i64 { x * 2 }
        #[jit(always)]
        fn via_value(x: i64) -> i64 { let f = double; f(x) }
        #[jit(always)]
        fn make(a: i64) -> Point { let mk = Point; mk(a, a + 1) }
        fn main() {
            let p = make(1);
            std::io::println(\"{} {} {}\", via_value(21), p.0, p.1);
        }";
    let events = jit_events(src);
    for name in ["via_value", "make"] {
        assert!(
            events.iter().any(|e| *e == format!("{name} compiled")),
            "expected `{name} compiled`, got {events:?}"
        );
    }
    assert_eq!(run(src), Ok("42 1 2\n".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_a_decorated_function_value_through_its_decorator() {
    // Loading a decorated function as a value goes through `def_value`, so the
    // decorator wraps it exactly as when interpreted.
    let src = "
        fn plus_one(f: fn(i64) -> i64) -> fn(i64) -> i64 { |x| f(x) + 1 }
        #[decorate(plus_one)]
        fn base(x: i64) -> i64 { x * 10 }
        #[jit(always)]
        fn call_it(x: i64) -> i64 { let f = base; f(x) }
        fn main() { std::io::println(\"{}\", call_it(4)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("41\n".into()));
    assert!(
        any_compiled(&vm),
        "call_it should have run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiled_unwrap_of_none_raises_like_the_interpreter() {
    // `Option::unwrap` now compiles (its `std::panic` is a `Def`); unwrapping
    // `None` in compiled code raises the interpreter's exact error.
    // 200 calls make `unwrap` hot, so it is compiled before the `None` call.
    let src = "
        fn main() {
            let total = 0;
            for i in 0..200 { total = total + Some(i).unwrap(); }
            let none: Option<i64> = None;
            none.unwrap();
        }";
    let (events, result) = run_with_jit_events(src);
    assert!(
        events.iter().any(|e| e == "Option::unwrap compiled"),
        "expected `Option::unwrap compiled`, got {events:?}"
    );
    assert_eq!(result, Err("called `unwrap` on `None`".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_calls_to_unit_functions() {
    // Functions without `-> T` whose bodies end in a statement or an `if`
    // return `()`; a caller (like a UI draw routine) can call them.
    let src = "
        struct S { n: i64 }
        fn bump(s: S) { s.n; }
        fn maybe(s: S, x: i64) { bump(s); if x > 1 { bump(s); } }
        fn forward(s: S) { bump(s) }
        fn five() { 5 }
        #[jit(always)]
        fn draw(s: S, x: i64) -> i64 { maybe(s, x); forward(s); five() + x }
        #[jit(always)]
        fn unit_of(s: S) -> bool { maybe(s, 3) == () }
        fn main() {
            let s = S { n: 1 };
            std::io::println(\"{} {} {}\", draw(s, 2), unit_of(s), maybe(s, 0) == ());
        }";
    let (out, _) = run_and_vm(src);
    assert_eq!(out, Ok("7 true true\n".into()));
    let events = jit_events(src);
    for name in ["draw", "unit_of", "maybe", "forward", "five"] {
        assert!(
            events.iter().any(|e| e == &format!("{name} compiled")),
            "{name} should compile: {events:?}"
        );
    }
}

#[cfg(feature = "jit")]
#[test]
fn jit_ignores_dead_blocks_when_typing() {
    // `None => return 0` leaves a dead block assigning `()` to the match
    // result. It must not type that result (the heap `K`) as a native int,
    // or the projection of the `Some` payload fails at runtime.
    let src = "
        struct K { x: i64 }
        impl K { fn twice(self, n: i64) -> i64 { self.x * n } }
        #[jit(always)]
        fn f(o: Option<K>, n: i64) -> i64 {
            let k = match o { Some(k) => k, None => return 0 };
            k.twice(n)
        }
        fn main() { std::io::println(\"{} {}\", f(Some(K { x: 4 }), 2), f(None, 2)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("8 0\n".into()));
    assert!(any_compiled(&vm), "f should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_an_early_return_match_on_a_self_field() {
    // The shape that failed in a game script: match a field of `self` with an
    // early return, call a method on the payload, read a cell through it.
    let src = "
        use std::cell;
        struct Stats { health: cell::Cell }
        struct Kit { x: i64 }
        impl Kit { fn bind(self, n: i64) -> Stats { Stats { health: cell::new(1.5) } } }
        struct Trainer { stats: Option<Kit> }
        impl Trainer {
            #[jit(always)]
            fn current(self, n: i64, key: str) -> f64 {
                let k = match self.stats { Some(k) => k, None => return 0.0 };
                let b = k.bind(n);
                if key == \"health\" { b.health.get() } else { 0.0 }
            }
        }
        fn main() {
            let t = Trainer { stats: Some(Kit { x: 1 }) };
            std::io::println(\"{} {}\", t.current(1, \"health\"), t.current(1, \"other\"));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("1.5 0\n".into()));
    assert!(
        any_compiled(&vm),
        "Trainer::current should have run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_a_generic_function() {
    // A `T` value is held as a whole `Value`, so one compiled `id` returns an
    // int and a string alike.
    let src = "
        #[jit(always)]
        fn id<T>(x: T) -> T { x }
        fn main() { std::io::println(\"{} {}\", id(5), id(\"five\")); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("5 five\n".into()));
    assert!(any_compiled(&vm), "id should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_option_predicates() {
    // `Option::is_some`/`is_none` are generic methods with a typed `self`.
    let events = jit_events(
        "
        fn main() {
            let some = Some(3);
            let none: Option<i64> = None;
            let hits = 0;
            for i in 0..200 { if some.is_some() && none.is_none() { hits = hits + 1; } }
            std::io::println(\"{}\", hits);
        }",
    );
    for name in ["Option::is_some", "Option::is_none"] {
        assert!(
            events.iter().any(|e| *e == format!("{name} compiled")),
            "expected `{name} compiled`, got {events:?}"
        );
    }
}

#[cfg(feature = "jit")]
#[test]
fn jit_eager_pass_runs_and_falls_back() {
    // `#[jit(eager)]` triggers compile-before-call; with no codegen yet it
    // caches as unsupported and the call interprets.
    let src = "
        #[jit(eager)]
        fn add(a: i64, b: i64) -> i64 { a + b }
        fn main() { std::io::println(\"{}\", add(2, 3)); }";
    assert_eq!(run(src), Ok("5\n".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_a_compiled_integer_function() {
    // `poly` is single-block i64 arithmetic, so the JIT compiles it and the
    // call runs native code through `run_compiled` (not the interpreter).
    let src = "
        #[jit(always)]
        fn poly(x: i64) -> i64 { x * x + 3 * x - 1 }
        fn main() { std::io::println(\"{}\", poly(5)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("39\n".into()));
    assert!(
        any_compiled(&vm),
        "poly should have run as native JIT code, not interpreted"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_unsigned_and_narrow_int_literal_arithmetic() {
    // An integer literal takes the type of the operand it meets, so `n + 1`
    // with a u64/usize/narrow `n` is arithmetic in that type, wrapping at its
    // width, and compiles. Each result is the interpreter's.
    for (ty, arg, expect) in [
        ("usize", "41", "42"),
        ("u64", "41", "42"),
        ("u8", "200", "201"),
        ("u8", "255", "0"), // 255 + 1 wraps to 0 at 8 bits
        ("i32", "41", "42"),
    ] {
        let src = format!(
            "#[jit(always)]
             fn f(n: {ty}) -> {ty} {{ n + 1 }}
             fn main() {{ std::io::println(\"{{}}\", f({arg})); }}"
        );
        let (out, vm) = run_and_vm(&src);
        assert_eq!(out, Ok(format!("{expect}\n")), "wrong result for {ty}");
        assert!(
            compiled_fn(&vm, "f"),
            "`f` with a {ty} parameter should compile to native code"
        );
    }
}

#[cfg(feature = "jit")]
#[test]
fn disable_jit_overrides_explicit_jit_always() {
    // `poly` is a compilable integer kernel.
    let body = "#[jit(always)]
        fn poly(x: i64) -> i64 { x * x + 3 * x - 1 }
        fn main() { std::io::println(\"{}\", poly(5)); }";

    // Control: without the switch, `#[jit(always)]` compiles poly.
    let (out, vm) = run_and_vm(body);
    assert_eq!(out, Ok("39\n".into()));
    assert!(!vm.shared.jit_switches.is_off());
    assert!(any_compiled(&vm), "control: #[jit(always)] should compile");

    // With `#![disable_jit]` on the entrypoint, nothing compiles — the explicit
    // `#[jit(always)]` is overridden — yet the program still runs (interpreted).
    let (out, vm) = run_and_vm(&format!("#![disable_jit]\n{body}"));
    assert_eq!(out, Ok("39\n".into()));
    assert!(vm.shared.jit_switches.is_off());
    assert!(
        !any_compiled(&vm),
        "disable_jit must suppress all compilation, even #[jit(always)]"
    );
}

#[cfg(feature = "jit")]
#[test]
fn disable_auto_jit_stops_adaptive_but_keeps_explicit_jit() {
    // `#![disable_auto_jit]` turns off hotpath detection only: an explicit
    // `#[jit(always)]` still compiles, unlike under `#![disable_jit]`.
    let src = "#![disable_auto_jit]
        #[jit(always)]
        fn poly(x: i64) -> i64 { x * x + 3 * x - 1 }
        fn main() { std::io::println(\"{}\", poly(5)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("39\n".into()));
    assert!(
        !vm.shared.jit_switches.is_off(),
        "disable_auto_jit is not a hard off"
    );
    assert!(
        !vm.shared.jit_switches.is_adaptive(),
        "disable_auto_jit turns off adaptive detection"
    );
    assert!(
        any_compiled(&vm),
        "an explicit #[jit(always)] still compiles under disable_auto_jit"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_a_compiled_loop() {
    // A `while` loop of i64 arithmetic + comparison: multiple blocks, branches,
    // no calls/div — the JIT compiles it and runs it as native code.
    let src = "
        #[jit(always)]
        fn sum_squares(n: i64) -> i64 {
            let total = 0;
            let i = 0;
            while i < n { total = total + i * i; i = i + 1; }
            total
        }
        fn main() { std::io::println(\"{}\", sum_squares(5)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("30\n".into())); // 0+1+4+9+16
    assert!(
        any_compiled(&vm),
        "the loop should have run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_division_and_shifts() {
    // div, rem, and both shifts in one compiled function.
    let src = "
        #[jit(always)]
        fn mix(a: i64, b: i64) -> i64 { (a / b) + (a % b) + (a << 1) + (a >> 1) }
        fn main() { std::io::println(\"{}\", mix(17, 5)); }";
    // 17/5=3, 17%5=2, 17<<1=34, 17>>1=8 => 47. Matches the interpreter.
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("47\n".into()));
    assert!(any_compiled(&vm), "mix should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_a_compiled_modular_loop() {
    // The `%` in the loop body is what `benchmark/cases/loop.xur` needs; it now
    // compiles rather than falling back.
    let src = "
        #[jit(always)]
        fn modsum(n: i64) -> i64 {
            let sum = 0;
            let i = 0;
            while i < n { sum = (sum + i * i) % 1000000007; i = i + 1; }
            sum
        }
        fn main() { std::io::println(\"{}\", modsum(100)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("328350\n".into())); // sum of i*i for i in 0..100
    assert!(
        any_compiled(&vm),
        "the modular loop should have run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiled_divide_by_zero_raises() {
    // The compiled zero-guard reproduces the interpreter's error exactly.
    let src = "
        #[jit(always)]
        fn div(a: i64, b: i64) -> i64 { a / b }
        fn main() { std::io::println(\"{}\", div(1, 0)); }";
    assert_eq!(run(src), Err("attempt to divide by zero".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_a_direct_call() {
    // One compiled function calls another; the call runs through the trampoline
    // rather than falling back to the interpreter.
    let src = "
        #[jit(always)]
        fn square(x: i64) -> i64 { x * x }
        #[jit(always)]
        fn sum_squares(a: i64, b: i64) -> i64 { square(a) + square(b) }
        fn main() { std::io::println(\"{}\", sum_squares(3, 4)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("25\n".into())); // 9 + 16
    assert!(
        any_compiled(&vm),
        "sum_squares/square should have run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_attribute_on_a_method_is_honoured() {
    // `#[jit(always)]` on an impl method compiles it on its first call, like on
    // a free function: the attribute is recorded for methods too.
    let src = "
        struct S { x: i64 }
        impl S {
            #[jit(always)]
            fn twice(self) -> i64 { self.x * 2 }
        }
        fn main() { std::io::println(\"{}\", S { x: 21 }.twice()); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("42\n".into()));
    assert!(
        any_compiled(&vm),
        "S::twice should have run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_recursion() {
    // Recursive fib: each level re-enters `run_compiled` through the call
    // helper, so this is native all the way down and matches the interpreter.
    let src = "
        #[jit(always)]
        fn fib(n: i64) -> i64 { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }
        fn main() { std::io::println(\"{}\", fib(20)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("6765\n".into())); // fib(20)
    assert!(any_compiled(&vm), "fib should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_mutual_recursion() {
    // `is_even`/`is_odd` call each other; both are compiled into one group, so
    // the cross-calls are direct native calls (not trampolines).
    let src = "
        #[jit(always)]
        fn is_even(n: i64) -> i64 { if n == 0 { 1 } else { is_odd(n - 1) } }
        #[jit(always)]
        fn is_odd(n: i64) -> i64 { if n == 0 { 0 } else { is_even(n - 1) } }
        fn main() { std::io::println(\"{} {}\", is_even(100), is_odd(100)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("1 0\n".into())); // 100 is even
    assert!(
        any_compiled(&vm),
        "is_even/is_odd should have run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_calls_an_uncompilable_callee_through_the_trampoline() {
    // `describe` has a string constant, so it isn't compilable and stays out of
    // the group; `compute`'s call to it falls back to the trampoline (VM
    // dispatch), while `compute` itself still runs native. Result must be right.
    let src = "
        fn describe(n: i64) -> i64 { let s = \"ignored\"; n * 2 }
        #[jit(always)]
        fn compute(n: i64) -> i64 { describe(n) + 1 }
        fn main() { std::io::println(\"{}\", compute(5)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("11\n".into())); // describe(5)=10, +1
    assert!(
        any_compiled(&vm),
        "compute should have run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_float_arithmetic() {
    // A pure-f64 polynomial: f64 consts, mul, add — all native, matching the
    // interpreter bit-for-bit.
    let src = "
        #[jit(always)]
        fn poly(x: f64) -> f64 { x * x + 2.0 * x + 1.0 }
        fn main() { std::io::println(\"{}\", poly(3.0)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("16\n".into())); // 9 + 6 + 1
    assert!(any_compiled(&vm), "poly should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_a_mixed_int_float_loop() {
    // An i64 loop counter alongside an f64 accumulator — the two register types
    // coexist (xur never mixes them in one op), and the function is call-free.
    let src = "
        #[jit(always)]
        fn fsum(n: i64) -> f64 {
            let s = 0.0;
            let i = 0;
            while i < n { s = s + 2.0; i = i + 1; }
            s
        }
        fn main() { std::io::println(\"{}\", fsum(5)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("10\n".into())); // 2.0 * 5
    assert!(any_compiled(&vm), "fsum should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_float_ordered_comparison_matches_normal_and_nan() {
    // A non-NaN ordered comparison works natively...
    let ok = "
        #[jit(always)]
        fn lt(a: f64, b: f64) -> i64 { if a < b { 1 } else { 0 } }
        fn main() { std::io::println(\"{}\", lt(1.5, 2.5)); }";
    assert_eq!(run(ok), Ok("1\n".into()));
    // ...and a NaN operand raises, exactly as the interpreter does.
    let nan = "
        #[jit(always)]
        fn lt(a: f64, b: f64) -> i64 { if a < b { 1 } else { 0 } }
        fn main() { let z = 0.0; std::io::println(\"{}\", lt(z / z, 1.0)); }";
    assert_eq!(run(nan), Err("cannot apply `<` to float and float".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_a_float_function_that_calls() {
    // `uses` touches f64 *and* calls `helper`; both compile and the call is a
    // direct native call passing/returning f64. (The old "float + call" cut
    // used to force this to interpret.)
    let src = "
        #[jit(always)]
        fn helper(x: f64) -> f64 { x + 1.0 }
        #[jit(always)]
        fn uses(x: f64) -> f64 { helper(x) * 2.0 }
        fn main() { std::io::println(\"{}\", uses(3.0)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("8\n".into())); // (3+1) * 2
    assert!(any_compiled(&vm), "uses should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_float_result_through_the_trampoline() {
    // `describe` uses a string constant, so it isn't in the kernel and is
    // reached through the trampoline — but it returns f64, so the trampoline
    // carries the f64 result back into the compiled `uses`.
    let src = "
        #[jit(always)]
        fn describe(x: f64) -> f64 { let s = \"hi\"; x + 1.0 }
        #[jit(always)]
        fn uses(x: f64) -> f64 { describe(x) * 2.0 }
        fn main() { std::io::println(\"{}\", uses(3.0)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("8\n".into())); // (3+1) * 2
    assert!(
        any_compiled(&vm),
        "uses should have run as native JIT code (describe via trampoline)"
    );
}

#[test]
fn jit_example_float_compose_runs() {
    // The `example/jit` script runs correctly whether or not the `jit` feature
    // is enabled (the attribute is a no-op without it); the other tests prove
    // the native path. This keeps the shipped example valid.
    let src = include_str!("../../../../example/jit/float_compose.xur");
    assert_eq!(run(src), Ok("25\n".into()));
}

#[test]
fn jit_example_conversions_runs() {
    let src = include_str!("../../../../example/jit/conversions.xur");
    assert_eq!(run(src), Ok("5\n1250\n".into()));
}

#[test]
fn jit_example_pointer_fields_runs() {
    let src = include_str!("../../../../example/jit/pointer_fields.xur");
    assert_eq!(run(src), Ok("8 8\n20 bounces\n".into()));
}

#[test]
fn jit_example_range_sum_runs() {
    let src = include_str!("../../../../example/jit/range_sum.xur");
    assert_eq!(run(src), Ok("5050\n".into()));
}

#[test]
fn jit_example_f32_dot_runs() {
    let src = include_str!("../../../../example/jit/f32_dot.xur");
    assert_eq!(run(src), Ok("11\n1.5\n".into()));
}

#[test]
fn jit_example_control_basics_runs() {
    let src = include_str!("../../../../example/jit/control_basics.xur");
    assert_eq!(run(src), Ok("true\nfalse\n20\n-1\n1\n".into()));
}
