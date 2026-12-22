//! Importing modules while a program runs.

use super::run_files;

#[test]
fn a_broken_module_fails_every_import_of_it() {
    let files = [
        (
            "main.xur",
            r#"fn main() {
                let name = "broken.xur";
                for attempt in 0..3 {
                    match std::try_import(name) {
                        Ok(module) => std::io::println("imported"),
                        Err(error) => std::io::println(error),
                    }
                }
            }"#,
        ),
        ("broken.xur", "pub fn f() { nope }"),
    ];
    let failed = "couldn't import `broken.xur` because it has errors\n";
    assert_eq!(run_files(&files).unwrap(), failed.repeat(3));
}

#[test]
fn a_directory_is_imported_through_the_programs_loader() {
    let files = [
        (
            "main.xur",
            r#"fn main() {
                let name = "plugins/first";
                let first = std::import(name);
                let again = std::import("plugins/first/lib.xur");
                std::io::println("{} {}", first.run(), again.run());
            }"#,
        ),
        ("plugins/first/lib.xur", "pub fn run() -> i64 { 7 }"),
    ];
    assert_eq!(run_files(&files).unwrap(), "7 7\n");
}

#[test]
fn a_type_parameter_call_can_import() {
    let files = [
        (
            "main.xur",
            r#"struct Plugin {}
            impl Plugin {
                fn load() -> i64 {
                    let name = "other.xur";
                    std::import(name).value()
                }
            }
            fn load<T>() -> i64 { T::load() }
            fn main() { std::io::println("{}", load::<Plugin>()); }"#,
        ),
        ("other.xur", "pub fn value() -> i64 { 7 }"),
    ];
    assert_eq!(run_files(&files).unwrap(), "7\n");
}
