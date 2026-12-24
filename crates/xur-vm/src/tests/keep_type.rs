//! A variable without a written type keeps the type of its first value.

use super::{run, run_files};

fn main_of(body: &str) -> Result<String, String> {
    run(&format!(
        "use std::io::println;\nuse std::any::type_of;\nfn main() {{ {body} }}"
    ))
}

const LET_AGAIN: &str =
    "a variable keeps the type of its first value; `let` it again, or declare it `let x: _`";

#[test]
fn a_value_of_another_type_is_not_assigned() {
    for (first, second, expected, found) in [
        ("1", "\"one\"", "`i64`", "`str`"),
        ("\"one\"", "1", "`str`", "`i64`"),
        ("[1]", "[\"a\"]", "`[i64]`", "`[str]`"),
        ("(1, 2)", "(1, \"b\")", "`(i64, i64)`", "`(i64, str)`"),
        ("()", "5", "`()`", "`i64`"),
        ("Some(1)", "5", "`Option`", "`i64`"),
        ("true", "()", "`bool`", "`()`"),
    ] {
        let error = main_of(&format!("let x = {first}; x = {second};")).unwrap_err();
        assert_eq!(
            error,
            format!("expected {expected}, found {found}: {LET_AGAIN}")
        );
    }
}

#[test]
fn a_float_in_an_integer_variable_says_to_write_a_float_first() {
    let expected = "expected `i64`, found `f64`: a variable keeps the type of its first value; \
                    make that a float, as in `0.0`";
    assert_eq!(
        main_of("let n = 0; n += 0.5;").unwrap_err(),
        "cannot apply `+` to integer and float"
    );
    assert_eq!(main_of("let n = 0; n = 0.5;").unwrap_err(), expected);
}

#[test]
fn letting_a_name_again_gives_it_another_type() {
    let body = "let x = 1; let x = \"one\"; println(\"{}\", x);";
    assert_eq!(main_of(body), Ok("one\n".into()));
}

#[test]
fn values_of_the_first_ones_type_are_assigned() {
    let body = r#"
        let best = None; best = Some(5); best = None;
        let late; late = 5; late = 6;
        let xs = []; xs = [1]; xs = [2, 3];
        let f = |x| x + 1; f = println; f = |x| x * 2;
        let s = "a"; s = s + "b";
        let (a, b) = (1, "x"); a = 2; b = "y";
        println("{} {} {} {} {} {} {}", best, late, xs, f(4), s, a, b);"#;
    assert_eq!(main_of(body), Ok("None 6 [2, 3] 8 ab 2 y\n".into()));
}

#[test]
fn a_number_is_converted_to_the_first_ones_type() {
    let body = r#"
        let x: f32 = 0.1;
        let v = x; v = v + x * 0.5;
        let wide = 0.0; wide = x;
        let small: u8 = 200;
        let n = small; n = 7; n = n + 1;
        let size = [1, 2].len(); size = size + 1;
        println("{} {} {} {}", type_of(v), type_of(wide), type_of(n), type_of(size) == type_of([1].len()));"#;
    assert_eq!(main_of(body), Ok("f32 f64 u8 true\n".into()));
    assert_eq!(
        main_of("let small: u8 = 200; let n = small; n = 300;"),
        Err("expected `u8`, found 300".into())
    );
}

#[test]
fn an_integer_literal_takes_the_type_of_the_first_typed_integer() {
    let body = r#"
        let b: u8 = 5;
        let best = 0; if b > best { best = b; }
        println("{}", type_of(best));
        best = 300;"#;
    assert_eq!(main_of(body), Err("expected `u8`, found 300".into()));
}

#[test]
fn a_variable_declared_without_a_value_takes_the_type_of_the_first() {
    let error = main_of("let x; x = 5; x = \"five\";").unwrap_err();
    assert_eq!(error, format!("expected `i64`, found `str`: {LET_AGAIN}"));
}

#[test]
fn closures_keep_the_types_of_what_they_capture_and_take() {
    let body = "let n = 1; let set = || { n = \"one\"; }; set();";
    let error = format!("expected `i64`, found `str`: {LET_AGAIN}");
    assert_eq!(main_of(body), Err(error.clone()));
    let body = "let f = |x| { x = \"one\"; x }; f(1);";
    assert_eq!(main_of(body), Err(error));
}

#[test]
fn a_record_and_a_struct_convert_as_where_the_type_is_written() {
    let src = r#"
        struct Point { x: i64 }
        fn main() {
            let p = Point { x: 1 };
            p = @{ x: 2 };
            std::io::println("{}", p);
        }"#;
    assert_eq!(run(src), Ok("Point { x: 2 }\n".into()));
}

#[test]
fn a_variable_declared_with_a_placeholder_changes_type() {
    let body = r#"
        let x: _ = 1; x = "one"; x = 0.5; x = x + 1.0;
        let (a, b): (_, i64) = (1, 2); a = "a";
        let f = |v: _| { v = "v"; v };
        let set = || { x = [1]; x }; 
        println("{} {} {} {} {}", x, a, b, f(1), set());"#;
    assert_eq!(main_of(body), Ok("1.5 a 2 v [1]\n".into()));
}

#[test]
fn dynamic_typing_lets_the_variables_of_a_file_change_type() {
    let src = r#"#![dynamic_typing]
        fn main() {
            let x = 1; x = "one";
            let set = || { x = 0.5; x };
            std::io::println("{} {}", x, set());
            let written: u8 = 1;
            written = "one";
        }"#;
    assert_eq!(run(src), Err("expected `u8`, found string".into()));
}

#[test]
fn dynamic_typing_is_only_for_the_file_that_says_it() {
    let loose = "pub fn change() -> str { let x = 1; x = \"changed\"; x }";
    let main = "use ::loose; fn main() { std::io::println(\"{}\", loose::change()); }";
    let run = |loose: &str, main: &str| run_files(&[("main.xur", main), ("loose.xur", loose)]);
    let dynamic = |source: &str| format!("#![dynamic_typing]\n{source}");

    assert_eq!(run(&dynamic(loose), main), Ok("changed\n".into()));
    assert!(run(loose, &dynamic(main)).is_err());
}
