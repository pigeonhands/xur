//! A loop that carries on in compiled code while it is running: the program
//! must not be able to tell when it changed over, or that it did.

use super::*;

differential!(
    a_while_loop_in_main,
    ["main::loop#0"],
    "30000 449985000 done\n",
    r#"
    fn main() {
        let i = 0;
        let sum = 0;
        while i < 30000 { sum = sum + i; i = i + 1; }
        std::io::println("{} {} {}", i, sum, "done");
    }"#
);

differential!(
    an_endless_loop_left_by_a_break,
    ["main::loop#0"],
    "20001 last\n",
    r#"
    fn main() {
        let i = 0;
        let word = "first";
        loop {
            i = i + 1;
            if i > 20000 { word = "last"; break; }
            if i % 2 == 0 { continue; }
            word = "odd";
        }
        std::io::println("{} {}", i, word);
    }"#
);

differential!(
    ranges_go_on_from_where_they_were,
    ["main::loop#0", "main::loop#1", "main::loop#2"],
    "199990000 200010000 12000 4950000\n",
    r#"
    fn main() {
        let below = 0;
        for i in 0..20000 { below = below + i; }
        let through = 0;
        for i in 0..=20000 { through = through + i; }
        let last = 0;
        for i in -9000..90000 { last = i; if i == 12000 { break; } }
        let nested = 0;
        for i in 0..1000 { for j in 0..100 { nested = nested + j; } }
        std::io::println("{} {} {} {}", below, through, last, nested);
    }"#
);

differential!(
    a_nest_is_entered_at_its_inner_loop,
    ["main::loop#0"],
    "19999900000 200000\n",
    r#"
    fn main() {
        let sum = 0;
        let rounds = 0;
        for i in 0..20 {
            for j in i * 10000..=i * 10000 + 9999 { sum = sum + j; rounds = rounds + 1; }
        }
        std::io::println("{} {}", sum, rounds);
    }"#
);

differential!(
    loops_over_a_list_a_string_and_bytes,
    // The bytes are gone over interpreted: the JIT takes `b` for a number
    // and for a value of any type.
    ["main::loop#1", "main::loop#2"],
    "199990000 20000 1940000\n",
    r#"
    fn main() {
        let xs = [];
        let text = "";
        for i in 0..20000 { xs.push(i); text = text + "a"; }
        let sum = 0;
        for x in xs { sum = sum + x; }
        let letters = 0;
        for c in text { if c == "a" { letters = letters + 1; } }
        let codes = 0;
        for b in text.bytes() { codes = codes + (b as i64); }
        std::io::println("{} {} {}", sum, letters, codes);
    }"#
);

differential!(
    a_struct_a_list_and_a_string_changed_in_the_loop,
    ["main::loop#0"],
    "20000 40007 [19999, 2, 20003] xxxx\n",
    r#"
    struct P { x: i64, y: i64 }
    fn main() {
        let p = P { x: 0, y: 7 };
        let before = p;
        let xs = [1, 2, 3];
        let tail = "";
        let i = 0;
        while i < 20000 {
            p.x = p.x + 1;
            p.y = p.y + 2;
            xs[0] = i;
            xs[2] = xs[2] + 1;
            if i % 5000 == 0 { tail = tail + "x"; }
            i = i + 1;
        }
        assert(before.x == 0 && before.y == 7);
        std::io::println("{} {} {} {}", p.x, p.y, xs, tail);
    }
    fn assert(ok: bool) { if !ok { std::io::println("changed the copy"); } }"#
);

differential!(
    variables_keep_their_number_types,
    ["main::loop#0"],
    "32 20000 2500 u8 usize f32 3000000000\n",
    r#"
    fn main() {
        let small: u8 = 0;
        let size: usize = 0;
        let half: f32 = 0.0;
        let big: u32 = 0;
        for i in 0..20000 {
            small = small ^ ((i % 64) as u8);
            size = size + 1;
            half = half + 0.125;
            big = 3000000000;
        }
        small = small | 32;
        std::io::println("{} {} {} {} {} {} {}", small, size, half,
            std::any::type_of(small), std::any::type_of(size), std::any::type_of(half), big);
    }"#
);

differential!(
    a_literal_counter_is_still_untyped_after_the_loop,
    ["main::loop#0"],
    "20232\n",
    r#"
    fn main() {
        let i = 0;
        while i < 20000 { i = i + 1; }
        // An `i64` could not be added to a `u16`.
        let more: u16 = 232;
        std::io::println("{}", more + i);
    }"#
);

differential!(
    an_error_in_the_loop_keeps_its_place,
    ["main::loop#0"],
    "",
    r#"
    fn main() {
        let i = 0;
        let left = 20000;
        while i < 90000 { left = left - 1; i = i + 100 / left; }
        std::io::println("{}", i);
    }"#
);

differential!(
    a_list_that_grows_under_the_loop_raises,
    ["main::loop#1"],
    "",
    r#"
    fn main() {
        let xs = [];
        for i in 0..20000 { xs.push(i); }
        for x in xs { if x == 15000 { xs.push(1); } }
    }"#
);

differential!(
    a_return_and_a_question_mark_in_the_loop,
    ["find::loop#0", "halve_all::loop#0"],
    "15000 Err(\"odd 14001\") Ok(20000)\n",
    r#"
    fn find(wanted: i64) -> i64 {
        let i = 0;
        loop { if i * i == wanted { return i; } i = i + 1; }
    }
    fn halve(n: i64, odd: i64) -> Result<i64, str> {
        if n == odd { return Err(std::fmt::format("odd {}", n)); }
        Ok(n)
    }
    fn halve_all(odd: i64) -> Result<i64, str> {
        let i = 0;
        while i < 20000 { i = halve(i, odd)? + 1; }
        Ok(i)
    }
    fn main() {
        std::io::println("{} {} {}", find(225000000), halve_all(14001), halve_all(-1));
    }"#
);

differential!(
    a_variable_first_set_late_in_the_loop,
    [],
    "15000\n",
    r#"
    fn main() {
        let found;
        for i in 0..20000 { if i == 15000 { found = i; } }
        std::io::println("{}", found);
    }"#
);

differential!(
    a_loop_met_again_with_another_type_has_another_version,
    ["main::loop#1"],
    "20000\n10000\n",
    r#"
    fn main() {
        for step in [1, 0.5] {
            let sum = step - step;
            let i = 0;
            // Keeps the outer loop interpreted.
            let kind = std::any::type_of(18446744073709551615);
            while i < 20000 { sum = sum + step; i = i + 1; }
            std::io::println("{}", sum);
        }
    }"#
);

differential!(
    an_inner_loop_runs_compiled_in_one_that_cannot,
    ["main::loop#1"],
    "19990000 u64\n",
    r#"
    fn main() {
        let sum = 0;
        let kind = std::any::type_of(1);
        for i in 0..10 {
            for j in 0..2000 { sum = sum + j; }
            // A literal above `i64::MAX` keeps the outer loop interpreted.
            kind = std::any::type_of(18446744073709551615);
        }
        std::io::println("{} {}", sum, kind);
    }"#
);

differential!(
    a_loop_builds_closures_and_calls_them,
    ["main::loop#0"],
    "200010000\n",
    r#"
    fn main() {
        let sum = 0;
        for i in 0..20000 { let add = |n| n + i; sum = sum + add(1); }
        std::io::println("{}", sum);
    }"#
);

#[test]
fn a_loop_is_not_compiled_twice_for_the_same_types() {
    let events = run_files(&[(
        "main.xur",
        r#"
    fn main() {
        for round in 0..3 {
            let kind = std::any::type_of(18446744073709551615);
            let i = 0;
            while i < 20000 { i = i + 1; }
        }
    }"#
        .to_owned(),
    )])
    .events;
    let compiled = events.iter().filter(|e| e.ends_with("compiled")).count();
    assert_eq!(compiled, 1, "{events:?}");
}

differential!(
    code_after_the_loop_need_not_compile,
    ["main::loop#0"],
    "20000 18446744073709551615\n",
    r#"
    fn main() {
        let i = 0;
        while i < 20000 { i = i + 1; }
        std::io::println("{} {}", i, 18446744073709551615);
    }"#
);

differential!(
    a_generic_function_s_loop_stays_interpreted,
    [],
    "20000 i64\n",
    r#"
    fn count<T>(to: i64) { let i = 0; while i < to { i = i + 1; }
        std::io::println("{} {}", i, std::any::type_name::<T>()); }
    fn main() { count::<i64>(20000); }"#
);

differential!(
    a_loop_in_a_closure_that_changes_its_captures,
    ["main::closure#0::loop#0"],
    "20000 0.5\n40000 0.25\n",
    r#"
    fn main() {
        let calls = 0;
        let half = 1.0;
        let count = |n: i64| {
            half = half / 2.0;
            for i in 0..n { calls = calls + 1; }
            std::io::println("{} {}", calls, half);
        };
        count(20000);
        count(20000);
    }"#
);

differential!(
    a_loop_in_a_closure_in_a_closure,
    ["main::closure#0::closure#0::loop#0"],
    "20000 20007\n",
    r#"
    fn main() {
        let outer = |from: i64| {
            let inner = |to: i64| { let i = from; while i < to { i = i + 1; } i };
            inner(from + 20000)
        };
        std::io::println("{} {}", outer(0), outer(7));
    }"#
);
