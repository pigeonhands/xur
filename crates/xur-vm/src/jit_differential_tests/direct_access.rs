//! Number and bool fields and list items, which compiled code reads and
//! writes by helpers that do only that, and everything those leave to the
//! full ones.

use super::*;

differential!(
    a_copied_struct_keeps_its_own_fields,
    ["copies", "held"],
    "1 5 9 false true\n1 5 3\n",
    r#"
    use std::io;
    struct P { x: i64, y: i64, on: bool }
    #[jit(always)]
    fn copies() {
        let p = P { x: 1, y: 2, on: false };
        p.x = 1;
        let q = p;
        q.x = 5;
        q.on = true;
        let r = q;
        r.y = 9;
        io::println("{} {} {} {} {}", p.x, q.x, r.y, p.on, r.on);
    }
    #[jit(always)]
    fn held() {
        let p = P { x: 1, y: 2, on: false };
        p.x = 1;
        let ps = [p, p];
        p.x = 5;
        let read = || p.x;
        p.y = 3;
        io::println("{} {} {}", ps[0].x, read(), p.y);
    }
    fn main() { copies(); held(); }"#
);

differential!(
    fields_of_every_number_type,
    ["change"],
    "200 -5 7 1.5 0.1 8 true\n",
    r#"
    use std::io;
    struct All { a: u8, b: i16, c: usize, d: f32, e: f64, f: isize, g: bool }
    #[jit(always)]
    fn change(small: u8, wide: usize) {
        let all = All { a: 0, b: 0, c: 0, d: 0.0, e: 0.0, f: 0, g: false };
        for i in 0..3 {
            all.a = small;
            all.b = -5;
            all.c = wide;
            all.d = 1.5;
            all.e = 0.1;
            all.f = 8;
            all.g = !all.g;
        }
        io::println("{} {} {} {} {} {} {}", all.a, all.b, all.c, all.d, all.e, all.f, all.g);
    }
    fn main() { change(200, 7); }"#
);

differential!(
    one_instruction_and_several_kinds_of_value,
    ["read", "first"],
    "1 2 1 5 7\n1 7 9 11 2\n",
    r#"
    use std::io;
    struct A { x: i64, y: i64 }
    struct B { y: i64, x: i64 }
    #[jit(always)]
    fn read(v: _) -> i64 { v.x }
    #[jit(always)]
    fn first(v: _) -> i64 { let n: i64 = v[1]; n }
    fn main() {
        let a = A { x: 1, y: 3 };
        let b = B { y: 4, x: 2 };
        io::println("{} {} {} {} {}", read(a), read(b), read(a), read(@{ x: 5 }), read(A { x: 7, y: 0 }));
        io::println("{} {} {} {} {}", first([0, 1]), first((6, 7)), first(#{1: 9}), first(b"\x00\x0b"), first([1, 2]));
    }"#
);

differential!(
    lists_of_every_sort_of_type,
    ["swap", "fill", "flip"],
    "[2, 1, 3]\n[200, 200] [1.5, 2.5]\n[7, 7]\n[false, true]\n",
    r#"
    use std::io;
    #[jit(always)]
    fn swap(xs: [i64]) {
        let held = xs[0];
        xs[0] = xs[1];
        xs[1] = held;
    }
    #[jit(always)]
    fn fill(small: [u8], floats: [f32], by: u8, wide: f64) {
        small[0] = by;
        small[1] = 200;
        floats[1] = wide;
    }
    #[jit(always)]
    fn flip(flags: [bool]) { for i in 0..2 { flags[i] = !flags[i]; } }
    fn main() {
        let xs = [1, 2, 3];
        swap(xs);
        io::println("{}", xs);
        let small: [u8] = [1, 2];
        let floats: [f32] = [1.5, 0.0];
        fill(small, floats, 200, 2.5);
        io::println("{} {}", small, floats);
        let undecided = [1, 2];
        for i in 0..20000 { undecided[i % 2] = 7; }
        io::println("{}", undecided);
        let flags = [true, false];
        flip(flags);
        io::println("{}", flags);
    }"#
);

/// Each access is made often enough to be compiled, then once where it can't
/// be made.
#[test]
fn what_is_left_to_the_full_access_raises_the_same() {
    let cases = [
        ("xs[at(i, 3)]", "xs[0]"),
        ("xs[at(i, -1)]", "xs[0]"),
        ("xs[at(i, 9223372036854775807)]", "xs[0]"),
        ("{ xs[at(i, 3)] = 1; }", "xs[0]"),
        ("{ xs[at(i, -4)] = 1; }", "xs[0]"),
        ("{ small[0] = big(i); }", "small[0]"),
        ("{ p.small = big(i); }", "p.small"),
        ("{ p.on = p.small; }", "p.on"),
        ("{ mixed[0] = \"text\"; mixed[0] = 2; }", "mixed[0]"),
        ("{ text[0] = 1; }", "text"),
        ("p.missing", "p.small"),
    ];
    for (access, shown) in cases {
        let src = format!(
            r#"use std::io;
            struct P {{ small: u8, on: bool }}
            fn at(i: i64, last: i64) -> i64 {{ if i < 30000 {{ 0 }} else {{ last }} }}
            fn big(i: i64) -> i64 {{ if i < 30000 {{ 1 }} else {{ 300 }} }}
            fn main() {{
                let xs: [i64] = [1, 2, 3];
                let small: [u8] = [1, 2];
                let mixed = [1, "a"];
                let text = "text";
                let p = P {{ small: 3, on: true }};
                let i: i64 = 0;
                while i <= 30000 {{
                    {access};
                    i = i + 1;
                }}
                io::println("{{}}", {shown});
            }}"#
        );
        same_compiled_and_interpreted(&src, &[]);
    }
}

differential!(
    a_closure_and_a_running_loop,
    ["main::loop#0", "main::closure#0"],
    "30000 30001 14999\n",
    r#"
    use std::io;
    struct P { x: i64, y: i64 }
    fn main() {
        let p = P { x: 0, y: 1 };
        let xs = [0, 0];
        xs.push(0);
        let i = 0;
        while i < 30000 {
            p.x = p.x + 1;
            p.y = p.y + xs[2] + 1;
            xs[i % 2] = i / 2;
            i = i + 1;
        }
        let read = |p, xs| p.x + xs[0];
        for i in 0..3000 { read(p, xs); }
        io::println("{} {} {}", p.x, p.y, read(p, xs) - p.x);
    }"#
);

differential!(
    threads_sharing_a_list,
    ["work"],
    "4000 8\n",
    r#"
    use std::{io, thread};
    #[jit(always)]
    fn work(xs: [i64], at: i64) {
        for i in 0..1000 {
            xs[at] = xs[at] + 1;
            xs.push(1);
        }
    }
    fn main() {
        let xs: [i64] = [0, 0, 0, 0];
        let threads = [];
        for at in 0..4 { threads.push(thread::spawn(|| work(xs, at))); }
        for t in threads { t.join(); }
        io::println("{} {}", xs[0] + xs[1] + xs[2] + xs[3], xs.len() / 500);
    }"#
);

differential!(
    pushes_onto_lists_of_every_sort,
    ["fill", "result", "main::loop#0"],
    "[1, 2] [1, 2] [1.5, 2] [true, true] [\"a\", 1, 2]\n() 1\n20001\n",
    r#"
    use std::io;
    #[jit(always)]
    fn fill(wide: [i64], small: [u8], floats: [f32], flags: [bool], mixed: _) {
        let half = 1.5;
        for i in 1..3 {
            wide.push(i);
            small.push(i);
            floats.push(half);
            flags.push(i > 0);
            mixed.push(i);
            half = half + 0.5;
        }
    }
    #[jit(always)]
    fn result(xs: [i64], n: i64) { let unit = xs.push(n); unit }
    fn main() {
        let wide: [i64] = [];
        let small: [u8] = [];
        let floats: [f32] = [];
        let flags: [bool] = [];
        let mixed: _ = ["a", 1];
        mixed.remove(1);
        fill(wide, small, floats, flags, mixed);
        io::println("{} {} {} {} {}", wide, small, floats, flags, mixed);
        let one: [i64] = [];
        io::println("{} {}", result(one, 4), one.len());
        let xs = [];
        let i = 0;
        while i <= 20000 { xs.push(i); i = i + 1; }
        io::println("{}", xs.len());
    }"#
);

differential!(
    a_method_named_push_that_is_not_a_lists,
    ["add"],
    "12\n[1, 7]\n",
    r#"
    use std::io;
    struct Total { sum: i64 }
    impl Total { fn push(self, n: i64) -> i64 { self.sum + n } }
    #[jit(always)]
    fn add(to: _, n: i64) { to.push(n) }
    fn main() {
        io::println("{}", add(Total { sum: 5 }, 7));
        let xs = [1];
        add(xs, 7);
        io::println("{}", xs);
    }"#
);

/// A push of what the list can't hold, and one onto the list a loop goes
/// over, raise as they do interpreted.
#[test]
fn pushes_left_to_the_method_raise_the_same() {
    for (list, push) in [
        (
            "let xs: [u8] = [];",
            "xs.push(if i < 30000 { 1 } else { 300 })",
        ),
        (
            "let xs: [i64] = [1];",
            "if i == 30000 { for x in xs { xs.push(i); } }",
        ),
        ("let xs = [1];", "xs.push(i, i)"),
    ] {
        let src = format!(
            r#"fn main() {{
                {list}
                let i: i64 = 0;
                while i <= 30000 {{ {push}; i = i + 1; }}
            }}"#
        );
        same_compiled_and_interpreted(&src, &[]);
    }
}

/// The host puts its own `push` in the place of the lists' while compiled
/// code is pushing: the pushes after that are calls of it.
#[test]
fn a_push_the_host_replaces_is_called() {
    use xur_runtime::{BuiltinType, RawSig, Value};
    let source = r#"
        #[jit(always)]
        fn fill(xs: [i64]) {
            for i in 0..5 {
                if i == 3 { host::replace_push(); }
                xs.push(i);
            }
        }
        fn main() {
            let xs: [i64] = [];
            fill(xs);
            std::io::println("{}", xs);
        }"#;
    let registry = Arc::new(xur_std::registry());
    let replaced = Arc::downgrade(&registry);
    registry.module("host").function("replace_push", move || {
        let registry = replaced.upgrade().unwrap();
        registry
            .builtin(BuiltinType::List)
            .raw_method_sig("push", RawSig::new(), |_, _| Ok(Value::Unit));
    });
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(MemoryFileLoader::new([("main.xur", source)])),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:?}");
    let output = Output::default();
    let vm = Vm::new(program, registry, Box::new(output.clone()));
    let compiled: Arc<Mutex<Vec<String>>> = Arc::default();
    let names = Arc::clone(&compiled);
    vm.set_jit_events(Box::new(move |event: &JitEvent| {
        if matches!(event.outcome, JitOutcome::Compiled) {
            names.lock().unwrap().push(event.name.clone());
        }
    }));
    vm.run_main().unwrap();
    assert_eq!(*output.0.lock().unwrap(), b"[0, 1, 2]\n");
    assert_eq!(*compiled.lock().unwrap(), ["fill"]);
}
