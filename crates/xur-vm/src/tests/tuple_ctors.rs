//! Tuple structs and variants: building and matching them checks the
//! number of fields and the fields' written types.

use super::run;

#[test]
fn a_tuple_constructor_checks_its_fields() {
    let src = r#"
        struct Pair(u8, u8);
        fn main() {
            let pair = Pair(1, 2);
            std::io::println("{} {}", std::any::type_of(pair.0), pair.1);
        }"#;
    assert_eq!(run(src), Ok("u8 2\n".into()));

    let too_big = "struct Pair(u8, u8); fn main() { Pair(300, 1); }";
    assert_eq!(run(too_big), Err("expected `u8`, found 300".into()));

    let wrong_type = "struct Pair(u8, u8); fn main() { Pair(1, \"two\"); }";
    assert_eq!(run(wrong_type), Err("expected `u8`, found string".into()));
}

#[test]
fn a_tuple_constructor_takes_one_value_per_field() {
    let too_few = "struct Pair(u8, u8); fn main() { Pair(1); }";
    assert_eq!(
        run(too_few),
        Err("`Pair` has 2 field(s) but 1 value(s) were supplied".into())
    );

    let too_many = "fn main() { Some(1, 2); }";
    assert_eq!(
        run(too_many),
        Err("`Some` has 1 field(s) but 2 value(s) were supplied".into())
    );

    let as_a_value = "struct Pair(u8, u8); fn main() { let make = Pair; make(1); }";
    assert_eq!(
        run(as_a_value),
        Err("`Pair` has 2 field(s) but 1 value(s) were supplied".into())
    );
}

#[test]
fn a_tuple_struct_pattern_names_every_field() {
    let too_few = "
        struct Pair(u8, u8);
        fn main() { let Pair(first) = Pair(1, 2); }";
    assert_eq!(
        run(too_few),
        Err("`Pair` has 2 field(s) but the pattern has 1".into())
    );

    let too_many = "
        fn main() { match Some(1) { Some(a, b) => {}, None => {} } }";
    assert_eq!(
        run(too_many),
        Err("`Some` has 1 field(s) but the pattern has 2".into())
    );
}

#[test]
fn a_variable_used_as_a_field_keeps_its_own_type() {
    let src = r#"
        struct Pair(u8, u8);
        struct Named { small: u8 }
        fn main() {
            let wide = 5;
            let pair = Pair(wide, wide);
            let named = Named { small: wide };
            std::io::println(
                "{} {} {}",
                std::any::type_of(wide),
                std::any::type_of(pair.0),
                std::any::type_of(named.small),
            );
        }"#;
    assert_eq!(run(src), Ok("i64 u8 u8\n".into()));
}
