//! Lists whose type nothing has decided yet, in code compiled for the values
//! it meets: the program must not be able to tell that one was looked at.

use super::*;

/// What an item is added to: 4 for a literal with no type of its own, 260 for
/// an `i64`.
const ADD: &str = "fn add(n: _) { let byte: u8 = 250; byte + n }\n";

/// Runs `main` with [`ADD`], both ways.
fn printed(main: &str, compiled: &[&str]) -> String {
    same_compiled_and_interpreted(&format!("{ADD}{main}"), compiled)
}

#[test]
fn a_loop_compiled_while_it_runs_leaves_a_list_undecided() {
    let main = r#"
    fn main() {
        let xs = [1, 2, 10];
        let i = 0;
        let small = 0;
        while i < 30000 {
            if add(xs[2]) == 4 { small = small + 1; }
            i = i + 1;
        }
        let small_ints: [u8] = xs;
        std::io::println("{} {}", small, small_ints[2]);
    }"#;
    assert_eq!(printed(main, &["main::loop#0"]), "30000 10\n");
}

#[test]
fn an_empty_list_a_loop_met_still_takes_the_type_of_its_first_item() {
    let main = r#"
    fn main() {
        let xs = [];
        let i = 0;
        let sum = 0;
        while i < 30000 { sum = sum + xs.len(); i = i + 1; }
        xs.push("word");
        std::io::println("{} {}", sum, xs[0]);
    }"#;
    assert_eq!(printed(main, &["main::loop#0"]), "0 word\n");
}

#[test]
fn a_list_in_a_tuple_a_loop_met_is_left_undecided() {
    let main = r#"
    fn main() {
        let pair = ([1, 10], 5);
        let i = 0;
        let small = 0;
        while i < 30000 {
            let (xs, _) = pair;
            if add(xs[1]) == 4 { small = small + 1; }
            i = i + 1;
        }
        let small_ints: [u8] = pair.0;
        std::io::println("{} {}", small, small_ints[1]);
    }"#;
    assert_eq!(printed(main, &["main::loop#0"]), "30000 10\n");
}

#[test]
fn a_list_decided_while_the_loop_runs() {
    let main = r#"
    fn main() {
        let xs = [1, 10];
        let i = 0;
        let small = 0;
        let large = 0;
        while i < 30000 {
            if i == 20000 { xs.push(3); }
            if add(xs[1]) == 4 { small = small + 1; } else { large = large + 1; }
            i = i + 1;
        }
        std::io::println("{} {}", small, large);
    }"#;
    assert_eq!(printed(main, &["main::loop#0"]), "20000 10000\n");
}

#[test]
fn a_closure_compiled_for_typed_lists_leaves_an_undecided_one() {
    let main = r#"
    fn main() {
        let last = |xs| add(xs[1]);
        let typed: [i64] = [1, 10];
        let i = 0;
        let large = 0;
        while i < 5000 { if last(typed) == 260 { large = large + 1; } i = i + 1; }
        let fresh = [1, 10];
        std::io::println("{} {} {}", large, last(fresh), last(fresh));
    }"#;
    assert_eq!(printed(main, &[]), "5000 4 4\n");
}

#[test]
fn a_decided_list_gives_the_same_answer_hot_and_cold() {
    let main = r#"
    fn last(xs: [i64]) { add(xs[1]) }
    fn main() {
        let pushed = [1, 10];
        pushed.push(3);
        let grown = [];
        grown.push(1);
        grown.push(10);
        let nested = [[1, 10], [2]];
        let i = 0;
        let large = 0;
        while i < 5000 {
            for xs in [pushed, grown, nested[0]] {
                if last(xs) == 260 { large = large + 1; }
            }
            i = i + 1;
        }
        std::io::println("{}", large);
    }"#;
    assert_eq!(printed(main, &["last"]), "15000\n");
}
