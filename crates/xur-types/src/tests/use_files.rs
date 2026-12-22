//! What a `use` of a script file binds is typed like the module or item
//! it names.

use super::{Options, check_files, error_lines};

const MODEL: &str = "pub struct Point { x: i64, y: i64 }
pub fn origin() -> Point { Point { x: 0, y: 0 } }
pub fn norm1(p: Point) -> i64 { p.x + p.y }
pub const LIMIT: u8 = 7;";

#[test]
fn names_from_a_used_file_have_their_types() {
    let checked = check_files(
        &[
            (
                "/main.xur",
                "use ::model::{self, Point, norm1 as norm, LIMIT};
use self::lib::model as again;
fn main() {
    let module = model;
    let a = model::origin();
    let b = Point { x: 1, y: 2 };
    let c = norm(b);
    let d = LIMIT;
    let e = again::norm1(a);
}",
            ),
            ("/model.xur", MODEL),
            ("/lib/model.xur", "pub use super::model::norm1;"),
        ],
        Options::default(),
    );
    assert_eq!(
        error_lines(&checked.program, &checked.registry, &checked.results),
        Vec::<String>::new()
    );
    for (name, ty) in [
        ("module", "module"),
        ("a", "Point"),
        ("b", "Point"),
        ("c", "i64"),
        ("d", "u8"),
        ("e", "i64"),
    ] {
        assert_eq!(checked.var(name), ty, "type of `{name}`");
    }
}

#[test]
fn a_mismatch_across_a_use_is_an_error() {
    let checked = check_files(
        &[
            (
                "/main.xur",
                "use ::model::{norm1, Point};
use ::model as m;
fn main() {
    norm1(\"p\");
    let p: Point = m::LIMIT;
}",
            ),
            ("/model.xur", MODEL),
        ],
        Options::default(),
    );
    assert_eq!(
        error_lines(&checked.program, &checked.registry, &checked.results),
        [
            "/main.xur:4:11: expected `Point`, found `str`",
            "/main.xur:5:20: expected `Point`, found `u8`",
        ]
    );
}
