//! Running programs whose files are loaded with `use`.

use super::run_files;

#[test]
fn a_used_file_is_the_module_an_import_of_it_gives() {
    let files = [
        (
            "main.xur",
            r#"use ::counter;
            use ::counter::START as from_use;
            const imported = std::import("./counter.xur");
            fn main() {
                let dynamic = std::import("counter" + ".xur");
                std::io::println("{} {} {} {}",
                    counter::START, from_use, imported::START, dynamic.START);
                std::io::println("{}", counter == imported && imported == dynamic);
            }"#,
        ),
        (
            "counter.xur",
            r#"pub const START: i64 = announce();
            fn announce() -> i64 { std::io::println("computing START"); 41 + 1 }"#,
        ),
    ];
    // The constant belongs to one module, so it is computed once however
    // the module is reached.
    assert_eq!(
        run_files(&files).unwrap(),
        "computing START\n42 42 42 42\ntrue\n"
    );
}

#[test]
fn nothing_of_a_used_file_runs_until_it_is_asked_for() {
    let files = [
        (
            "main.xur",
            r#"use ::loud;
            fn main() { std::io::println("main"); std::io::println("{}", loud::VALUE); }"#,
        ),
        (
            "loud.xur",
            r#"pub const VALUE: i64 = shout();
            fn shout() -> i64 { std::io::println("loud"); 1 }"#,
        ),
    ];
    assert_eq!(run_files(&files).unwrap(), "main\nloud\n1\n");
}

#[test]
fn two_files_that_use_each_other_run() {
    let files = [
        (
            "main.xur",
            r#"use ::even::is_even;
            fn main() { std::io::println("{} {}", is_even(10), is_even(7)); }"#,
        ),
        (
            "even.xur",
            r#"use ::odd;
            pub fn is_even(n: i64) -> bool { if n == 0 { true } else { odd::is_odd(n - 1) } }"#,
        ),
        (
            "odd.xur",
            r#"use ::even::is_even;
            pub fn is_odd(n: i64) -> bool { if n == 0 { false } else { is_even(n - 1) } }"#,
        ),
    ];
    assert_eq!(run_files(&files).unwrap(), "true false\n");
}

#[test]
fn a_used_module_is_a_value() {
    let files = [
        (
            "main.xur",
            r#"use ::{circle, square as box};
            fn main() {
                let shapes = [circle, box];
                for shape in shapes {
                    std::io::println("{} {}", shape.name(), shape.area(2));
                }
                let picked = shapes[1];
                std::io::println("{}", picked.hidden());
            }"#,
        ),
        (
            "circle.xur",
            r#"pub fn name() -> str { "circle" }
            pub fn area(r: i64) -> i64 { 3 * r * r }"#,
        ),
        (
            "square.xur",
            r#"pub fn name() -> str { "square" }
            pub fn area(side: i64) -> i64 { side * side }
            fn hidden() -> str { "members reached through a value are not checked for `pub`" }"#,
        ),
    ];
    assert_eq!(
        run_files(&files).unwrap(),
        "circle 12\nsquare 4\nmembers reached through a value are not checked for `pub`\n"
    );
}

#[test]
fn items_types_and_reexports_of_used_files() {
    let files = [
        (
            "app/main.xur",
            r#"use ::model::{self, Point, Kind as Sort};
            use self::ui::panel as view;
            use ::api::{describe, geometry};
            fn main() {
                let p = Point { x: 3, y: 4 };
                std::io::println("{} {}", model::norm1(p), p.sum());
                let sort = Sort::Big;
                std::io::println("{}", match sort { Sort::Big => "big", Sort::Small => "small" });
                std::io::println("{}", view::title());
                std::io::println("{} {}", describe(p), geometry::norm1(Point { x: 1, y: 1 }));
            }"#,
        ),
        (
            "app/model.xur",
            r#"pub struct Point { x: i64, y: i64 }
            impl Point { pub fn sum(self) -> i64 { self.x + self.y } }
            pub enum Kind { Big Small }
            pub fn norm1(p: Point) -> i64 { p.x + p.y }"#,
        ),
        (
            "app/ui/panel.xur",
            r#"use super::model::Kind;
            use super::super::shared::NAME;
            use self::rows;
            pub fn title() -> str { std::fmt::format("{} {}", NAME, rows::count()) }"#,
        ),
        ("app/ui/rows.xur", "pub fn count() -> i64 { 2 }"),
        ("shared.xur", r#"pub const NAME: str = "panel";"#),
        (
            "app/api.xur",
            r#"pub use ::model as geometry;
            pub use self::text::describe;"#,
        ),
        (
            "app/text.xur",
            r#"use ::model::Point;
            pub fn describe(p: Point) -> str { std::fmt::format("({}, {})", p.x, p.y) }"#,
        ),
    ];
    assert_eq!(run_files(&files).unwrap(), "7 7\nbig\npanel 2\n(3, 4) 2\n");
}

#[test]
fn a_module_imported_while_running_uses_files_from_the_project_root() {
    let files = [
        (
            "app/main.xur",
            r#"use ::shared;
            fn main() {
                let path = "plugins/first.xur";
                let plugin = std::import(path);
                std::io::println("{} {}", plugin.run(), shared::calls());
            }"#,
        ),
        (
            "app/shared.xur",
            r#"pub fn tool() -> str { "root tool" }
            pub fn calls() -> i64 { 1 }"#,
        ),
        (
            "app/plugins/first.xur",
            r#"use ::shared;
            use self::helper;
            pub fn run() -> str { std::fmt::format("{} + {}", shared::tool(), helper::name()) }"#,
        ),
        (
            "app/plugins/helper.xur",
            r#"pub fn name() -> str { "helper" }"#,
        ),
        (
            "app/plugins/shared.xur",
            r#"pub fn tool() -> str { "wrong" }"#,
        ),
    ];
    assert_eq!(run_files(&files).unwrap(), "root tool + helper 1\n");
}

#[test]
fn a_directory_is_used_as_its_lib_file() {
    let files = [
        (
            "main.xur",
            r#"use ::plugins::first;
            use ::plugins::first::helper;
            fn main() {
                let again = std::import("plugins/first");
                std::io::println("{} {} {}", first::run(), helper::double(4), again == first);
            }"#,
        ),
        (
            "plugins/first/lib.xur",
            r#"use self::helper;
            pub fn run() -> i64 { helper::double(7) }"#,
        ),
        (
            "plugins/first/helper.xur",
            "pub fn double(n: i64) -> i64 { n * 2 }",
        ),
    ];
    assert_eq!(run_files(&files).unwrap(), "14 8 true\n");
}
