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

#[test]
fn a_thread_can_import_while_another_checks_types() {
    // One thread imports module after module while the main one converts
    // records to a struct, which reads the program at several levels of
    // one check.
    let modules: Vec<(String, String)> = (0..300)
        .map(|i| (format!("m{i}.xur"), "pub fn one() -> i64 { 1 }".to_owned()))
        .collect();
    let main = r#"
        struct Config { port: i64 }
        fn port_of<T>(config: T) -> i64 { config.port }
        fn main() {
            let importer = std::thread::spawn(|| {
                let loaded = 0;
                for i in 0..300 {
                    let name = std::fmt::format("m{}.xur", i);
                    loaded = loaded + std::import(name).one();
                }
                loaded
            });
            let sum = 0;
            for i in 0..20000 { sum = sum + port_of::<Config>(@{ port: 1 }); }
            std::io::println("{} {}", importer.join(), sum);
        }"#;
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut files = vec![("main.xur", main)];
        files.extend(
            modules
                .iter()
                .map(|(name, src)| (name.as_str(), src.as_str())),
        );
        let _ = done.send(run_files(&files));
    });
    let result = finished
        .recv_timeout(std::time::Duration::from_secs(120))
        .expect("the importing and the checking thread wait on each other");
    assert_eq!(result.unwrap(), "300 20000\n");
}

#[test]
fn a_module_function_called_many_times_stays_the_right_one() {
    // Two modules with a function of the same name, a decorated one, and
    // an import between the calls.
    let files = [
        (
            "main.xur",
            r#"fn main() {
                let (a_name, b_name, c_name) = ("a.xur", "b.xur", "c.xur");
                let a = std::import(a_name);
                let b = std::import(b_name);
                let out = [];
                for round in 0..3 {
                    out.push(a.value());
                    out.push(b.value());
                    out.push(a.grown(round));
                    if round == 1 { out.push(std::import(c_name).value()); }
                }
                std::io::println("{}", out);
            }"#,
        ),
        (
            "a.xur",
            r#"fn twice(f: fn(i64) -> i64) -> fn(i64) -> i64 { |x| f(f(x)) }
            pub fn value() -> i64 { 1 }
            #[decorate(twice)]
            pub fn grown(x: i64) -> i64 { x + 10 }"#,
        ),
        ("b.xur", "pub fn value() -> i64 { 2 }"),
        ("c.xur", "pub fn value() -> i64 { 3 }"),
    ];
    assert_eq!(
        run_files(&files).unwrap(),
        "[1, 2, 20, 1, 2, 21, 3, 1, 2, 22]\n"
    );
}
