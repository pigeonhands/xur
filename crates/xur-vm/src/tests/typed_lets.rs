//! `let x: T = ...`: what the written type is passed to, and what it does to
//! the values assigned to `x` later.

use super::run;

#[test]
fn the_type_on_a_let_is_not_passed_to_a_call_inside_its_initialiser() {
    // `Label` describes the literal, not the `T` of the call in its field,
    // which is inferred from the argument.
    let src = r#"
        struct Plain {}
        impl Plain { fn tag() -> str { "plain" } }
        struct Label { text: str }
        impl Label { fn tag() -> str { "label" } }
        fn tag_of<T>(value: T) -> str { T::tag() }
        fn main() {
            let label: Label = Label { text: tag_of(Plain {}) };
            std::io::println("{}", label.text);
        }"#;
    assert_eq!(run(src), Ok("plain\n".into()));
}

#[test]
fn the_type_on_a_let_is_the_type_argument_of_its_initialiser() {
    let src = r#"
        struct Label { text: str }
        impl Label { fn tag() -> Label { Label { text: "label" } } }
        fn make<T>() -> T { T::tag() }
        fn checked<T>() -> Result<T, str> { Ok(T::tag()) }
        fn both() -> Result<str, str> {
            let direct: Label = make();
            let unwrapped: Label = checked()?;
            Ok(direct.text + unwrapped.text)
        }
        fn main() { std::io::println("{}", both()); }"#;
    assert_eq!(run(src), Ok("Ok(\"labellabel\")\n".into()));
}

#[test]
fn a_typed_let_leaves_the_variable_it_reads_as_it_was() {
    let src = r#"
        struct Point { x: i64 }
        fn main() {
            let n = 300;
            let small: u16 = n;
            let wide = 70000 + n;
            let third = 0.1;
            let rounded: f32 = third;
            let fields = @{ x: 1 };
            let point: Point = fields;
            std::io::println("{} {} {}", small, wide, std::any::type_of(small));
            std::io::println("{} {}", third, rounded as f64);
            std::io::println("{} {}", point, fields);
        }"#;
    let expected = "300 70300 u16\n0.1 0.10000000149011612\nPoint { x: 1 } { x: 1 }\n";
    assert_eq!(run(src), Ok(expected.into()));
}

#[test]
fn an_assigned_value_takes_the_declared_type() {
    let src = r#"
        use std::any::type_of;
        use std::io::println;
        struct Point { x: i64 }
        fn halve(v: f32) { v = v * 0.5; type_of(v) }
        fn main() {
            let x: f32 = 0.1;
            let v: f32 = 0.0;
            v = v + x * 0.5;
            println("{} {}", type_of(v), v as f64);
            v += 0.2;
            println("{} {}", type_of(v), v as f64);
            let n: u16 = 5;
            n = 7;
            println("{} {}", type_of(n), n);
            let later: f32;
            later = 0.1;
            println("{} {}", type_of(later), later as f64);
            let (a, b): (f32, u8) = (0.5, 1);
            a = 0.1;
            b = 2;
            println("{} {}", type_of(a), type_of(b));
            println("{}", halve(3.0));
            let set = || { v = 0.1; };
            set();
            let point: Point = Point { x: 1 };
            point = @{ x: 2 };
            println("{}", point);
            let free: _ = 0;
            free = 0.5;
            println("{}", type_of(free));
        }"#;
    let expected = "f32 0.05000000074505806\nf32 0.25\nu16 7\nf32 0.10000000149011612\nf32 u8\n\
                    f32\nPoint { x: 2 }\nf64\n";
    assert_eq!(run(src), Ok(expected.into()));
}

#[test]
fn an_assignment_leaves_the_variable_it_reads_as_it_was() {
    let src = r#"
        fn main() {
            let third = 0.1;
            let rounded: f32 = 0.0;
            rounded = third;
            let n = 300;
            let small: u16 = 0;
            small = n;
            std::io::println("{} {} {}", third, rounded as f64, 70000 + n);
        }"#;
    let expected = "0.1 0.10000000149011612 70300\n";
    assert_eq!(run(src), Ok(expected.into()));
}

#[test]
fn a_value_of_another_type_is_not_assigned() {
    let assign = |declared: &str, value: &str| {
        run(&format!("fn main() {{ let x: {declared}; x = {value}; }}")).unwrap_err()
    };
    assert_eq!(assign("u8", "300"), "expected `u8`, found 300");
    assert_eq!(assign("str", "5"), "expected `str`, found integer");
    assert_eq!(assign("i64", "0.5"), "expected `i64`, found float");
}

#[test]
fn an_operator_on_declared_numbers_gives_the_declared_type() {
    // Assigning such a result needs no check; that every operator does give
    // the type is what makes it so.
    for ty in [
        "i8", "i16", "i32", "i64", "isize", "u8", "u16", "u32", "u64", "usize", "f32", "f64",
    ] {
        let is_float = ty.starts_with('f');
        let one = if is_float { "1.0" } else { "1" };
        let operators: &[&str] = if is_float {
            &["+", "-", "*", "/", "%"]
        } else {
            &["+", "-", "*", "/", "%", "&", "|", "^"]
        };
        for op in operators {
            // The bitwise operators have no compound assignment.
            let compound = match *op {
                "&" | "|" | "^" => format!("c = c {op} {one}"),
                op => format!("c {op}= {one}"),
            };
            let src = format!(
                "fn main() {{ let a: {ty} = {one}; let b: {ty} = {one}; let c: {ty} = {one};
                 a = a {op} b; {compound};
                 std::io::println(\"{{}} {{}}\", std::any::type_of(a), std::any::type_of(c)); }}"
            );
            assert_eq!(run(&src), Ok(format!("{ty} {ty}\n")), "{src}");
        }
    }
}

#[test]
fn a_variable_without_a_value_is_not_assigned_to_a_number() {
    let src = "fn main() { let unset: i64; let n: i64 = 1; n = unset; }";
    assert_eq!(run(src), Err("expected `i64`, found unit".into()));
}
