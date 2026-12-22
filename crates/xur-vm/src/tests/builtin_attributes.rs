//! The attributes the language itself reads: `#[decorate(..)]`, `#[try(..)]`
//! and `#[coerce(..)]`, in each shape they may be written.

use super::run;

#[test]
fn decorators_take_literal_arguments_and_paths() {
    let src = "
        use std::io;
        fn scale(by: i64, label: str, exact: bool, ratio: f64) -> fn(fn(i64) -> i64) -> fn(i64) -> i64 {
            |f| |n| {
                io::println(\"{} {} {}\", label, exact, ratio);
                f(n) * by
            }
        }
        fn plus_one(f: fn(i64) -> i64) -> fn(i64) -> i64 { |n| f(n) + 1 }
        #[decorate(scale(3, \"tripled\", true, 0.5))]
        fn id(n: i64) -> i64 { n }
        // Several in one attribute: each wraps the result of the one before.
        #[decorate(scale(-2, \"negated\", false, 1.5), plus_one)]
        fn both(n: i64) -> i64 { n }
        // A name that is no function, a literal and a `key = value` are
        // not decorators.
        #[decorate(missing, 4, key = 5)]
        fn plain(n: i64) -> i64 { n }
        #[decorate]
        fn bare(n: i64) -> i64 { n }
        fn main() {
            io::println(\"{}\", id(2));
            io::println(\"{}\", both(2));
            io::println(\"{} {}\", plain(2), bare(2));
        }";
    assert_eq!(
        run(src),
        Ok("tripled true 0.5\n6\nnegated false 1.5\n-3\n2 2\n".into())
    );
}

#[test]
fn try_names_the_variant_to_unwrap_as_a_string() {
    let src = |attribute: &str| {
        format!(
            "{attribute}
             enum Load {{ Got(i64) Missing }}
             fn load() -> Load {{ Load::Got(Load::Got(4)? + 1) }}
             fn main() {{
                 match load() {{
                     Load::Got(n) => std::io::println(\"{{}}\", n),
                     Load::Missing => std::io::println(\"missing\"),
                 }}
             }}"
        )
    };
    assert_eq!(run(&src("#[try(unwrap = \"Got\")]")), Ok("5\n".into()));
    assert_eq!(
        run(&src("#[try(other = 1, unwrap = \"Got\")]")),
        Ok("5\n".into())
    );
    let add_unwrap = Err("cannot apply `?` to `Load`: add #[try(unwrap = VariantName)]".into());
    assert_eq!(run(&src("#[try]")), add_unwrap);
    assert_eq!(run(&src("#[try(unwrap)]")), add_unwrap);
    assert_eq!(run(&src("#[try(unwrap = 1)]")), add_unwrap);
    assert_eq!(run(&src("#[try = \"Got\"]")), add_unwrap);
    assert_eq!(run(&src("")), add_unwrap);
    assert_eq!(
        run(&src("#[try(unwrap = \"Gone\")]")),
        Err("`?` attribute names variant `Gone` which does not exist".into())
    );
}

#[test]
fn coerce_strict_requires_every_field() {
    let src = |attribute: &str| {
        format!(
            "{attribute}
             struct Point {{ x: i64, tag: Option<str> }}
             struct Small {{ x: i64 }}
             fn main() {{
                 let p = Small {{ x: 1 }} as Point;
                 std::io::println(\"{{}}\", p.x);
             }}"
        )
    };
    assert_eq!(run(&src("")), Ok("1\n".into()));
    assert_eq!(run(&src("#[coerce]")), Ok("1\n".into()));
    assert_eq!(run(&src("#[coerce(lenient)]")), Ok("1\n".into()));
    assert_eq!(run(&src("#[coerce = \"strict\"]")), Ok("1\n".into()));
    assert_eq!(run(&src("#[coerce(\"strict\")]")), Ok("1\n".into()));
    let strict = run(&src("#[coerce(strict)]"));
    assert!(strict.is_err(), "{strict:?}");
    assert_eq!(run(&src("#[coerce(lenient, strict)]")), strict);
}
