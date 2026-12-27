//! A function its loops make hot: the loop that is running carries on in
//! compiled code (see `running_loops`), and the next call compiles the
//! function.

use super::*;

differential!(
    a_function_called_a_few_times_with_a_long_loop_compiles,
    ["work"],
    "49995000 49995000 49995000\n",
    r#"
    fn work(n: i64) -> i64 {
        let sum = 0;
        let i = 0;
        while i < n { sum = sum + i; i = i + 1; }
        sum
    }
    fn main() { std::io::println("{} {} {}", work(10000), work(10000), work(10000)); }"#
);

differential!(
    a_function_called_once_with_a_long_loop_finishes_the_loop_compiled,
    ["once::loop#0"],
    "49995000\n",
    r#"
    fn once(n: i64) -> i64 {
        let sum = 0;
        for i in 0..n { sum = sum + i; }
        sum
    }
    fn main() { std::io::println("{}", once(10000)); }"#
);

differential!(
    an_error_in_the_call_after_a_loop_made_the_function_hot_keeps_its_place,
    ["divide_after"],
    "10\n",
    r#"
    fn divide_after(n: i64, by: i64) -> i64 {
        let i = 0;
        while i < n { i = i + 1; }
        i / by
    }
    fn main() {
        std::io::println("{}", divide_after(10000, 1000));
        std::io::println("{}", divide_after(10000, 0));
    }"#
);

differential!(
    a_function_made_hot_by_a_loop_is_compiled_with_those_it_calls,
    ["outer", "step"],
    "20000 20000\n",
    r#"
    fn step(i: i64) -> i64 { i + 2 }
    fn outer(n: i64) -> i64 {
        let i = 0;
        while i < n { i = step(i); }
        i
    }
    fn main() { std::io::println("{} {}", outer(20000), outer(20000)); }"#
);

/// The JIT's decisions for `src`, run as written.
fn events_of(src: &str) -> Vec<String> {
    run_files(&[("main.xur", src.to_owned())]).events
}

#[test]
fn a_short_loop_does_not_make_a_function_hot() {
    let events = events_of(
        r#"
    fn work(n: i64) -> i64 {
        let sum = 0;
        let i = 0;
        while i < n { sum = sum + i; i = i + 1; }
        sum
    }
    fn main() { std::io::println("{} {}", work(2000), work(2000)); }"#,
    );
    assert!(events.is_empty(), "{events:?}");
}

#[test]
fn a_loop_does_not_compile_a_function_marked_never() {
    let events = events_of(
        r#"
    #[jit(never)]
    fn work(n: i64) -> i64 {
        let i = 0;
        while i < n { i = i + 1; }
        i
    }
    fn main() { std::io::println("{} {}", work(10000), work(10000)); }"#,
    );
    assert!(events.is_empty(), "{events:?}");
}

#[test]
fn a_loop_compiles_nothing_when_only_marked_functions_are_compiled() {
    let src = r#"
    fn work(n: i64) -> i64 {
        let i = 0;
        while i < n { i = i + 1; }
        i
    }
    fn main() { std::io::println("{} {}", work(10000), work(10000)); }"#;
    let events = events_of(&format!("#![disable_auto_jit]{src}"));
    assert!(events.is_empty(), "{events:?}");
}

#[test]
fn a_function_a_loop_made_hot_is_decided_once() {
    // A literal above `i64::MAX` keeps `work` interpreted, all but its loop:
    // the second call asks, and the third doesn't ask again.
    let events = events_of(
        r#"
    fn work(n: i64) -> u64 {
        let i = 0;
        while i < n { i = i + 1; }
        18446744073709551615
    }
    fn main() { std::io::println("{} {} {}", work(10000), work(10000), work(10000)); }"#,
    );
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[0], "work::loop#0 compiled");
    assert!(events[1].starts_with("work fallback"), "{events:?}");
}

#[test]
fn a_loop_in_a_closure_does_not_make_the_closure_hot() {
    let events = events_of(
        r#"
    fn main() {
        let count = |n: i64| { let i = 0; while i < n { i = i + 1; } i };
        std::io::println("{} {}", count(10000), count(10000));
    }"#,
    );
    assert_eq!(events, ["main::closure#0::loop#0 compiled"]);
}

const SHORT_LOOPS_OVER_FIVE_CALLS: &str = r#"
    fn work(n: i64) -> i64 {
        let sum = 0;
        let i = 0;
        while i < n { sum = sum + i; i = i + 1; }
        sum
    }
    fn main() {
        std::io::println("{}", work(2000) + work(2000) + work(2000) + work(2000) + work(2000));
    }"#;

differential!(
    the_rounds_of_a_function_s_loops_add_up_over_its_calls,
    ["work"],
    "9995000\n",
    SHORT_LOOPS_OVER_FIVE_CALLS
);

#[test]
fn rounds_are_counted_towards_the_function_that_loops() {
    // `main` calls `inner` from a loop of its own, but nearly every round
    // is one of `inner`'s loop: `inner` is what gets hot.
    let events = events_of(
        r#"
    fn inner(n: i64) -> i64 {
        let i = 0;
        while i < n { i = i + 1; }
        i
    }
    fn main() {
        let total = 0;
        for k in 0..8 { total = total + inner(2000); }
        std::io::println("{}", total);
    }"#,
    );
    assert_eq!(events, ["inner::loop#0 compiled", "inner compiled"]);
}

differential!(
    numbers_used_in_nested_loops,
    ["f"],
    "81 45\n",
    r#"
    #[jit(always)]
    fn f(n: u8) -> str {
        let count = n;
        let half = 0.0;
        for i in 0..4 {
            let j = 0;
            while j < 5 {
                count = count + 4;
                half = half + 2.25;
                j = j + 1;
            }
        }
        std::fmt::format("{} {}", count, half)
    }
    fn main() { std::io::println("{}", f(1)); }"#
);

differential!(
    a_number_set_in_one_branch_of_a_loop,
    ["f"],
    "0 0 5 0\n",
    r#"
    #[jit(always)]
    fn f(at: i64) -> str {
        let seen = "";
        for i in 0..4 {
            let step = 0;
            if i == at { step = 5; }
            seen = std::fmt::format("{}{}{}", seen, if i == 0 { "" } else { " " }, step);
        }
        seen
    }
    fn main() { std::io::println("{}", f(2)); }"#
);

differential!(
    a_range_kept_in_a_variable_is_gone_over_from_its_start_each_time,
    ["f"],
    "12\n",
    r#"
    #[jit(always)]
    fn f(n: i64) -> i64 {
        let r = 0..3;
        let rounds = 0;
        let k = 0;
        while k < n { for i in r { rounds = rounds + 1; } k = k + 1; }
        rounds
    }
    fn main() { std::io::println("{}", f(4)); }"#
);
