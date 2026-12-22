//! A call of a compiled function does what a call of an interpreted one
//! does before its body runs.

use super::{run, run_files};

#[test]
fn a_compiled_function_imports_relative_to_its_own_module() {
    let files = [
        (
            "main.xur",
            r#"fn main() {
                let name = "plugins/first/lib.xur";
                std::io::println("{}", std::import(name).load());
            }"#,
        ),
        (
            "plugins/first/lib.xur",
            r#"#[jit(always)]
            pub fn load() -> i64 {
                let name = "helper.xur";
                std::import(name).value()
            }"#,
        ),
        ("plugins/first/helper.xur", "pub fn value() -> i64 { 7 }"),
    ];
    assert_eq!(run_files(&files), Ok("7\n".into()));
}

#[test]
fn a_compiled_function_checks_the_number_of_arguments() {
    let src = "
        #[jit(always)]
        fn add(a: i64, b: i64) -> i64 { a + b }
        fn main() { let f = add; std::io::println(\"{}\", f(1)); }";
    assert_eq!(
        run(src),
        Err("`add` takes 2 argument(s) but 1 were supplied".into())
    );
}
