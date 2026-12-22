//! `as` between a `#[repr(..)]` enum and integers.

use super::run;

const ENUMS: &str = "
#[repr(u8)]
enum Size { Small = 1, Large = 2 }
#[repr(u32)]
enum Flags { Low = 1, Big = 0x80000000 }
enum Plain { A, B }
";

/// Runs `body` in `main`, after the enums above.
fn run_main(body: &str) -> Result<String, String> {
    run(&format!("{ENUMS}\nfn main() {{ {body} }}"))
}

#[test]
fn a_variant_converts_to_its_discriminant() {
    assert_eq!(
        run_main(
            "let n = Size::Large as u8;
             std::io::println(\"{} {} {}\", n, Size::Small as i64, Flags::Big as u32);"
        ),
        Ok("2 1 2147483648\n".into())
    );
    // It takes the width cast to: with another `u8`, it makes a `[u8]`.
    assert_eq!(
        run_main(
            "let n = Size::Large as u8;
             std::io::println(\"{}\", std::any::type_name_val([n, 3 as u8]));"
        ),
        Ok("[u8]\n".into())
    );
}

#[test]
fn a_discriminant_that_does_not_fit_is_an_error() {
    assert_eq!(
        run_main("Flags::Big as u8;"),
        Err("`Flags::Big` is 2147483648, which doesn't fit in `u8`".into())
    );
}

#[test]
fn an_integer_converts_to_the_variant_with_its_value() {
    assert_eq!(
        run_main(
            "let s = 2 as Size;
             let name = match s { Size::Small => \"small\", Size::Large => \"large\" };
             std::io::println(\"{}\", name);"
        ),
        Ok("large\n".into())
    );
    assert_eq!(
        run_main("7 as Size;"),
        Err("no variant of `Size` is 7".into())
    );
}

#[test]
fn an_enum_without_a_repr_does_not_convert() {
    assert_eq!(
        run_main("Plain::A as u8;"),
        Err("expected `u8`, found `Plain`".into())
    );
    assert_eq!(
        run_main("0 as Plain;"),
        Err("expected `Plain`, found integer".into())
    );
}

#[cfg(feature = "jit")]
#[test]
fn compiled_code_converts_the_same() {
    let src = format!(
        "{ENUMS}
        #[jit(always)]
        fn to_n(s: Size) -> i64 {{ (s as u8) as i64 }}
        #[jit(always)]
        fn from_n(n: i64) -> Size {{ n as Size }}
        fn main() {{ std::io::println(\"{{}} {{}}\", to_n(Size::Large), from_n(1) == Size::Small); }}"
    );
    assert_eq!(run(&src), Ok("2 true\n".into()));
}

#[test]
fn variants_may_share_a_value() {
    let src = |body: &str| {
        format!(
            "#[repr(u8)]
             enum Key {{ Enter = 13, Return = 13, Space = 32, Blank = 32, Gap = 32 }}
             fn name(key: Key) -> str {{
                 match key {{
                     Key::Enter => \"enter\",
                     Key::Return => \"return\",
                     Key::Space => \"space\",
                     Key::Blank => \"blank\",
                     Key::Gap => \"gap\",
                 }}
             }}
             fn main() {{ {body} }}"
        )
    };
    // Each converts to the shared number.
    assert_eq!(
        run(&src(
            "std::io::println(\"{} {} {}\", Key::Enter as u8, Key::Return as u8, Key::Gap as u8);"
        )),
        Ok("13 13 32\n".into())
    );
    // The number converts to the variant declared first with it.
    assert_eq!(
        run(&src(
            "std::io::println(\"{} {}\", name(13 as Key), name(32 as Key));"
        )),
        Ok("enter space\n".into())
    );
    // The variants stay different values: each is itself in a `match` and
    // equal only to itself.
    assert_eq!(
        run(&src("std::io::println(
                 \"{} {} {} {} {}\",
                 name(Key::Return),
                 Key::Enter == Key::Return,
                 Key::Return == Key::Return,
                 Key::Enter as u8 == Key::Return as u8,
                 (Key::Return as u8) as Key == Key::Enter,
             );")),
        Ok("return false true true true\n".into())
    );
    assert_eq!(
        run(&src("33 as Key;")),
        Err("no variant of `Key` is 33".into())
    );
}
