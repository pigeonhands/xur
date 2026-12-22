//! An operand that is a variable keeps the value it had when it was
//! evaluated, whatever the operands after it assign.

use super::run;

fn prints(body: &str) -> String {
    let items = "
        struct Pair { a: i64, b: i64 }
        fn first(a: i64, b: i64) -> i64 { a }
        fn first_list(a: [i64], b: i64) -> [i64] { a }";
    run(&format!("{items}\nfn main() {{ {body} }}")).unwrap()
}

#[test]
fn a_binary_operand_is_read_before_the_next_one_assigns_it() {
    assert_eq!(
        prints("let x = 1; std::io::println(\"{}\", x + { x = 10; x });"),
        "11\n"
    );
    assert_eq!(
        prints("let x = 1; if x < { x = 5; 3 } { std::io::println(\"less\"); }"),
        "less\n"
    );
    assert_eq!(
        prints("let x = 1; std::io::println(\"{}\", x - { x += 4; x });"),
        "-4\n"
    );
}

#[test]
fn the_items_of_a_literal_are_read_in_order() {
    assert_eq!(
        prints("let y = 1; std::io::println(\"{}\", [y, { y = 2; y }, y]);"),
        "[1, 2, 2]\n"
    );
    assert_eq!(
        prints("let z = 1; std::io::println(\"{}\", (z, { z = 7; 0 }, z));"),
        "(1, 0, 7)\n"
    );
    assert_eq!(
        prints(
            "let p = 1; let pair = Pair { a: p, b: { p = 2; p } }; std::io::println(\"{} {}\", pair.a, pair.b);"
        ),
        "1 2\n"
    );
    assert_eq!(
        prints(
            "let r = 1; let rec = @{ a: r, b: { r = 2; r } }; std::io::println(\"{} {}\", rec.a, rec.b);"
        ),
        "1 2\n"
    );
}

#[test]
fn arguments_are_read_in_order() {
    assert_eq!(
        prints("let f = 2; std::io::println(\"{}\", first(f, { f = 9; 1 }));"),
        "2\n"
    );
    assert_eq!(
        prints(
            "let xs = [1]; std::io::println(\"{}\", xs.len() + first_list(xs, { xs = [1, 2, 3]; 0 }).len());"
        ),
        "2\n"
    );
    assert_eq!(
        prints("let xs = [1, 2]; std::io::println(\"{}\", xs[{ xs = [7, 8]; 0 }]);"),
        "1\n"
    );
}

#[test]
fn an_operand_nothing_assigns_is_not_copied() {
    assert_eq!(
        prints("let x = 1; let y = 2; std::io::println(\"{}\", x + { y = 10; y } + first(x, y));"),
        "12\n"
    );
}
