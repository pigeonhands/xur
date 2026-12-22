//! `let x: T = ...`: what the written type is passed to.

use super::run;

#[test]
fn the_type_on_a_let_is_not_passed_to_a_call_inside_its_initialiser() {
    // `Label` describes the literal, not the `T` of the call in its field,
    // which is inferred from the argument.
    let src = r#"
        struct Plain {}
        impl Plain { fn tag() -> str { "plain" } }
        struct Label { text: str }
        impl Label { fn tag() -> str { "label" } }
        fn tag_of<T>(value: T) -> str { T::tag() }
        fn main() {
            let label: Label = Label { text: tag_of(Plain {}) };
            std::io::println("{}", label.text);
        }"#;
    assert_eq!(run(src), Ok("plain\n".into()));
}

#[test]
fn the_type_on_a_let_is_the_type_argument_of_its_initialiser() {
    let src = r#"
        struct Label { text: str }
        impl Label { fn tag() -> Label { Label { text: "label" } } }
        fn make<T>() -> T { T::tag() }
        fn checked<T>() -> Result<T, str> { Ok(T::tag()) }
        fn both() -> Result<str, str> {
            let direct: Label = make();
            let unwrapped: Label = checked()?;
            Ok(direct.text + unwrapped.text)
        }
        fn main() { std::io::println("{}", both()); }"#;
    assert_eq!(run(src), Ok("Ok(\"labellabel\")\n".into()));
}
