//! Variables given a struct, an enum or a list of them, with no type written:
//! compiled code goes by the type of what was built, and has to be right about
//! it however the variable changes.

use super::*;

/// `body` after some structs, and a `main` that prints `step(0..3000)` summed.
fn stepped(body: &str) -> String {
    format!(
        r#"
        struct Point {{ x: i64, y: i64 }}
        impl Point {{
            fn sum(self) -> i64 {{ self.x + self.y }}
            fn moved(self, by: i64) -> Point {{ Point {{ x: self.x + by, y: self.y }} }}
        }}
        struct Other {{ x: i64, y: f64 }}
        impl Other {{ fn sum(self) -> i64 {{ self.x * 100 }} }}
        enum Shape {{ Empty, Square(i64), Rect {{ w: i64, h: i64 }} }}
        impl Shape {{
            fn area(self) -> i64 {{
                match self {{
                    Shape::Empty => 0,
                    Shape::Square(side) => side * side,
                    Shape::Rect {{ w, h }} => w * h,
                }}
            }}
        }}
        struct Holder<T> {{ value: T }}
        struct Path {{ points: [Point] }}
        {body}
        fn main() {{
            let total = 0;
            for n in 0..3000 {{ total = total + step(n); }}
            std::io::println("{{}}", total);
        }}"#
    )
}

/// The sum both runs of [`stepped`] print, `step` having been compiled.
fn sum_of_steps(body: &str) -> i64 {
    let printed = same_compiled_and_interpreted(&stepped(body), &["step"]);
    printed.trim().parse().unwrap()
}

/// The numbers below 3000 added up.
const NUMBERS: i64 = 2999 * 3000 / 2;

#[test]
fn fields_and_methods_of_a_new_struct() {
    let sum = sum_of_steps(
        "fn step(n: i64) {
             let p = Point { x: n, y: 1 };
             p.x = p.x + 1;
             p.sum() + p.y
         }",
    );
    assert_eq!(sum, NUMBERS + 3 * 3000);
}

#[test]
fn a_struct_in_a_variable_with_a_written_type() {
    let sum = sum_of_steps("fn step(n: i64) { let p: Point = Point { x: n, y: 1 }; p.sum() }");
    assert_eq!(sum, NUMBERS + 3000);
}

#[test]
fn a_struct_replaced_by_another() {
    let sum = sum_of_steps(
        "fn next(p: _) { p.moved(1) }
         fn step(n: i64) {
             let p = Point { x: n, y: 1 };
             p = p.moved(2);
             p = next(p);
             p.sum()
         }",
    );
    assert_eq!(sum, NUMBERS + 4 * 3000);
}

#[test]
fn an_enum_that_changes_variant() {
    let sum = sum_of_steps(
        "fn step(n: i64) {
             let s = Shape::Empty;
             let before = s.area();
             if n % 2 == 0 { s = Shape::Square(2); } else { s = Shape::Rect { w: n, h: 1 }; }
             before + s.area()
         }",
    );
    assert_eq!(sum, 1500 * 4 + 1500 * 1500);
}

#[test]
fn a_record_given_to_a_variable_holding_a_struct() {
    let sum = sum_of_steps(
        "fn step(n: i64) {
             let p = Point { x: 0, y: 0 };
             p = @{ x: n, y: 2 };
             p.sum()
         }",
    );
    assert_eq!(sum, NUMBERS + 2 * 3000);
}

#[test]
fn a_variable_given_one_of_two_structs() {
    let sum = sum_of_steps(
        "fn step(n: i64) {
             let p = if n % 2 == 0 { Point { x: n, y: 0 } } else { Other { x: 1, y: 0.5 } };
             p.sum()
         }",
    );
    assert_eq!(sum, 1499 * 1500 + 1500 * 100);
}

#[test]
fn a_struct_a_closure_changes() {
    let sum = sum_of_steps(
        "fn step(n: i64) {
             let p = Point { x: n, y: 0 };
             let raise = |by| { p.y = p.y + by; p.y };
             let last = raise(1) + raise(2);
             p.sum() + last
         }",
    );
    // Whatever a closure's change of a captured struct does, it does in both.
    assert!(sum > NUMBERS);
}

#[test]
fn generic_structs_with_other_arguments() {
    let sum = sum_of_steps(
        "fn kept(h: Holder<i64>) -> Holder<i64> { h }
         fn step(n: i64) {
             let h = kept(Holder { value: n });
             let first = h.value;
             h = Holder { value: \"four\" };
             first + h.value.len()
         }",
    );
    assert_eq!(sum, NUMBERS + 4 * 3000);
}

#[test]
fn structs_in_a_list() {
    let sum = sum_of_steps(
        "fn step(n: i64) {
             let ps = [Point { x: n, y: 1 }, Point { x: 2, y: 3 }];
             let total = 0;
             for p in ps { total = total + p.sum(); }
             ps[1] = Point { x: 5, y: 0 };
             ps.push(Point { x: 1, y: 1 });
             for i in 0..3 { total = total + ps[i].sum(); }
             let i = 0;
             while i < 4 { total = total + ps[i % 2].x; i = i + 1; }
             total
         }",
    );
    assert_eq!(sum, 4 * NUMBERS + (1 + 5 + 1 + 5 + 2 + 10) * 3000);
}

#[test]
fn a_list_of_two_kinds_of_struct() {
    let sum = sum_of_steps(
        "fn step(n: i64) {
             let ps = [Point { x: n, y: 1 }, Other { x: 2, y: 0.5 }];
             let total = 0;
             for p in ps { total = total + p.sum(); }
             total + ps[n % 2].x
         }",
    );
    assert_eq!(sum, NUMBERS + 201 * 3000 + 1499 * 1500 + 2 * 1500);
}

#[test]
fn a_new_list_where_a_list_type_is_written() {
    let sum = sum_of_steps(
        "fn total(ps: [Point]) -> i64 { let t = 0; for p in ps { t = t + p.sum(); } t }
         fn step(n: i64) {
             let path = Path { points: [Point { x: n, y: 1 }] };
             total([Point { x: 1, y: 1 }, path.points[0]])
         }",
    );
    assert_eq!(sum, NUMBERS + 3 * 3000);
}

#[test]
fn a_slice_of_a_list_is_a_list() {
    let sum = sum_of_steps(
        "fn step(n: i64) {
             let ps = [Point { x: n, y: 1 }, Point { x: 2, y: 3 }];
             let all = 0..2;
             let which = 0;
             let one = ps[which];
             ps[0..1].len() + ps[all].len() + one.sum()
         }",
    );
    assert_eq!(sum, NUMBERS + 4 * 3000);
}

#[test]
fn an_index_that_is_a_number_or_a_range() {
    let sum = sum_of_steps(
        "fn step(n: i64) {
             let ps = [Point { x: n, y: 1 }, Point { x: 2, y: 3 }];
             let at = if n % 2 == 0 { 0 + 1 } else { 0..2 };
             let found = ps[at];
             if n % 2 == 0 { found.x } else { found.len() }
         }",
    );
    assert_eq!(sum, 2 * 3000);
}

#[test]
fn a_list_of_tuples_keeps_its_own_types() {
    let program = r#"
    fn wide(pairs: [(i64, i64)]) -> i64 { pairs.len() }
    fn pair(a: u8) -> (i64, i64) { (a, a) }
    fn step(a: u8) -> i64 { wide([pair(a), pair(a)]) }
    fn main() {
        let i = 0;
        while i < 3000 { step(1); i = i + 1; }
        std::io::println("{}", step(2));
    }"#;
    // Both say the list isn't a `[(i64, i64)]`, or both that it is.
    same_compiled_and_interpreted(program, &[]);
}
