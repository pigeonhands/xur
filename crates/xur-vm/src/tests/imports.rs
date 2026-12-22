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

#[test]
fn a_member_of_a_module_value_is_the_value_its_name_has() {
    let files = [
        (
            "main.xur",
            r#"fn main() {
                let name = "shapes.xur";
                let shapes = std::import(name);
                std::io::println("{} {}", shapes.grow(1), shapes.is_marker(shapes.Marker));
                let grow = shapes.grow;
                std::io::println("{}", grow(5));
            }"#,
        ),
        (
            "shapes.xur",
            r#"pub struct Marker;
            pub fn is_marker(value: Marker) -> bool { value is Marker }
            fn twice(f: fn(i64) -> i64) -> fn(i64) -> i64 { |x| f(f(x)) }
            #[decorate(twice)]
            pub fn grow(x: i64) -> i64 { x + 1 }"#,
        ),
    ];
    assert_eq!(run_files(&files).unwrap(), "3 true\n7\n");
}
