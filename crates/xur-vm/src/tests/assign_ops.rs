//! Compound assignment: `place op= value` evaluates the place once.

use super::run;

#[test]
fn every_compound_operator() {
    let src = r#"
    fn main() {
        let x = 100;
        x += 5; std::io::println("{}", x);
        x -= 3; std::io::println("{}", x);
        x *= 2; std::io::println("{}", x);
        x /= 4; std::io::println("{}", x);
        x %= 7; std::io::println("{}", x);
        x <<= 4; std::io::println("{}", x);
        x >>= 2; std::io::println("{}", x);
        let s = "a";
        s += "b";
        std::io::println(s);
    }"#;
    assert_eq!(run(src).unwrap(), "105\n102\n204\n51\n2\n32\n8\nab\n");
}

#[test]
fn index_of_a_compound_assignment_is_evaluated_once() {
    let src = r#"
    struct Counter { calls: i64 }
    fn main() {
        let calls = [0];
        let next = || { calls[0] += 1; calls[0] - 1 };
        let xs = [10, 20, 30];
        xs[next()] += 1;
        xs[next()] *= 3;
        std::io::println("{} {}", xs, calls[0]);
    }"#;
    assert_eq!(run(src).unwrap(), "[11, 60, 30] 2\n");
}

#[test]
fn nested_places_are_evaluated_once() {
    let src = r#"
    struct Inner { count: i64 }
    struct Outer { inner: Inner, items: [Inner] }
    fn main() {
        let calls = [0];
        let pick = |i| { calls[0] += 1; i };
        let outer = Outer { inner: Inner { count: 1 }, items: [Inner { count: 5 }, Inner { count: 7 }] };
        outer.inner.count += 10;
        outer.items[pick(1)].count -= 2;
        (outer.inner.count) *= 2;
        std::io::println("{} {} {} {}", outer.inner.count, outer.items[0].count, outer.items[1].count, calls[0]);
    }"#;
    assert_eq!(run(src).unwrap(), "22 5 5 1\n");
}

#[test]
fn compound_assignment_to_a_non_place_is_an_error() {
    let src = r#"
    fn one() -> i64 { 1 }
    fn main() { one() += 1; }"#;
    assert_eq!(run(src).unwrap_err(), "this cannot be assigned to");
}

#[test]
fn a_field_of_an_indexed_place_evaluates_the_index_once() {
    let src = r#"
        struct Point { x: i64 }
        fn main() {
            let points = [Point { x: 1 }, Point { x: 2 }];
            let calls = [0];
            let next = || { calls[0] += 1; calls[0] - 1 };
            points[next()].x = 9;
            std::io::println("{} {} {}", points[0].x, points[1].x, calls[0]);
        }"#;
    assert_eq!(run(src), Ok("9 2 1\n".into()));
}
