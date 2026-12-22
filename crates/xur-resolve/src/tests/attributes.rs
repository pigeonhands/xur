//! What each reader of an attribute's arguments gives for every shape of
//! attribute: the input of a registered native attribute, the arguments a
//! macro sees for the attribute that triggers it, and those it sees for an
//! attribute on a field or function of the item.

use xur_ast::{Attribute, NodeIdGen};
use xur_span::SourceMap;

/// The one attribute written as `attribute`.
fn parse(attribute: &str) -> Attribute {
    let source = format!("{attribute} struct Target;");
    let (items, diags) = xur_parser::parse_items(
        &source,
        &mut SourceMap::default(),
        &mut NodeIdGen::default(),
    );
    let messages: Vec<_> = diags.into_iter().map(|diag| diag.message).collect();
    assert_eq!(messages, Vec::<String>::new(), "`{attribute}` parses");
    let [item] = &items[..] else {
        panic!("`{attribute}` is on one item");
    };
    let [attr] = &item.attrs[..] else {
        panic!("`{attribute}` is one attribute");
    };
    attr.clone()
}

/// The input a registered native attribute is parsed from:
/// `words | key=value pairs | plain literals`.
fn native_input(attribute: &str) -> String {
    let input = crate::collect::attr_input(&parse(attribute).meta);
    let pairs: Vec<_> = input
        .pairs
        .iter()
        .map(|(key, value)| format!("{key}={value:?}"))
        .collect();
    let args: Vec<_> = input.args.iter().map(|arg| format!("{arg:?}")).collect();
    format!(
        "{} | {} | {}",
        input.words.join(" "),
        pairs.join(" "),
        args.join(" ")
    )
}

/// The arguments a macro triggered by the attribute is given.
fn macro_args(attribute: &str) -> String {
    render_pairs(&crate::expand::extract_attr_args(&parse(attribute)))
}

/// What a macro sees of the attribute on a field or function:
/// `name | arguments | value`.
fn macro_member_attr(attribute: &str) -> String {
    let attrs = crate::expand::extract_field_attrs(&[parse(attribute)]);
    let [attr] = &attrs[..] else {
        panic!("one attribute gives one");
    };
    format!(
        "{} | {} | {}",
        attr.name,
        render_pairs(&attr.args),
        attr.value.as_deref().unwrap_or("-")
    )
}

fn render_pairs(pairs: &[(String, String)]) -> String {
    let pairs: Vec<_> = pairs
        .iter()
        .map(|(key, value)| format!("{key}={value:?}"))
        .collect();
    pairs.join(" ")
}

/// Each shape of attribute written in the scripts and tests of this
/// repository, then what a registered native attribute, a macro triggered
/// by it, and a macro reading it on a field or function is given.
const SHAPES: &[(&str, &str, &str, &str)] = &[
    ("#[jit]", " |  | ", "", "jit |  | -"),
    (
        "#[jit(always)]",
        "always |  | ",
        "always=\"\"",
        "jit | always=\"\" | -",
    ),
    ("#[gen::twin]", " |  | ", "", " |  | -"),
    ("#[repr(C)]", "C |  | ", "C=\"\"", "repr | C=\"\" | -"),
    ("#[repr(u8)]", "u8 |  | ", "u8=\"\"", "repr | u8=\"\" | -"),
    (
        "#[repr(packed)]",
        "packed |  | ",
        "packed=\"\"",
        "repr | packed=\"\" | -",
    ),
    ("#[repr(align(4))]", " |  | ", "", "repr |  | -"),
    (
        "#[repr(C, packed)]",
        "C packed |  | ",
        "C=\"\" packed=\"\"",
        "repr | C=\"\" packed=\"\" | -",
    ),
    (
        "#[try(unwrap = \"Ok\")]",
        " | unwrap=Str(\"Ok\") | ",
        "unwrap=\"Ok\"",
        "try | unwrap=\"Ok\" | -",
    ),
    (
        "#[try(unwrap)]",
        "unwrap |  | ",
        "unwrap=\"\"",
        "try | unwrap=\"\" | -",
    ),
    (
        "#[coerce(strict)]",
        "strict |  | ",
        "strict=\"\"",
        "coerce | strict=\"\" | -",
    ),
    (
        "#[decorate(twice)]",
        "twice |  | ",
        "twice=\"\"",
        "decorate | twice=\"\" | -",
    ),
    ("#[decorate(repeat(3))]", " |  | ", "", "decorate |  | -"),
    (
        "#[endian(Big)]",
        "Big |  | ",
        "Big=\"\"",
        "endian | Big=\"\" | -",
    ),
    ("#[label(\"x\")]", " |  | Str(\"x\")", "", "label |  | -"),
    (
        "#[options(\"a\", \"b\")]",
        " |  | Str(\"a\") Str(\"b\")",
        "",
        "options |  | -",
    ),
    (
        "#[range(0, 100)]",
        " |  | Int(0) Int(100)",
        "",
        "range |  | -",
    ),
    (
        "#[range(0.5, 10, step = 0.5)]",
        " | step=Float(0.5) | Float(0.5) Int(10)",
        "step=\"0.5\"",
        "range | step=\"0.5\" | -",
    ),
    (
        "#[field(offset = 8)]",
        " | offset=Int(8) | ",
        "offset=\"8\"",
        "field | offset=\"8\" | -",
    ),
    (
        "#[mono_field = \"health\"]",
        " |  | ",
        "value=\"health\"",
        "mono_field |  | health",
    ),
    (
        "#[mono_method(name = \"Run\", params = 2)]",
        " | name=Str(\"Run\") params=Int(2) | ",
        "name=\"Run\" params=\"2\"",
        "mono_method | name=\"Run\" params=\"2\" | -",
    ),
    (
        "#[mono_proxy(asm = \"A\", ns = \"N\", class = \"C\")]",
        " | asm=Str(\"A\") ns=Str(\"N\") class=Str(\"C\") | ",
        "asm=\"A\" ns=\"N\" class=\"C\"",
        "mono_proxy | asm=\"A\" ns=\"N\" class=\"C\" | -",
    ),
    (
        "#[il2cpp_field(name = \"x\", fixed)]",
        "fixed | name=Str(\"x\") | ",
        "name=\"x\" fixed=\"\"",
        "il2cpp_field | name=\"x\" fixed=\"\" | -",
    ),
    (
        "#[std::mark(level = 3)]",
        " | level=Int(3) | ",
        "level=\"3\"",
        " | level=\"3\" | -",
    ),
    (
        "#[probe(level = 1, tag = \"t\", fast)]",
        "fast | level=Int(1) tag=Str(\"t\") | ",
        "level=\"1\" tag=\"t\" fast=\"\"",
        "probe | level=\"1\" tag=\"t\" fast=\"\" | -",
    ),
    (
        "#[flag(on = true)]",
        " | on=Bool(true) | ",
        "on=\"true\"",
        "flag | on=\"true\" | -",
    ),
    // The shapes the readers used to disagree on.
    (
        "#[shape(key = 1)]",
        " | key=Int(1) | ",
        "key=\"1\"",
        "shape | key=\"1\" | -",
    ),
    (
        "#[shape(a::b = 1)]",
        " |  | ",
        "a::b=\"1\"",
        "shape | a::b=\"1\" | -",
    ),
    (
        "#[shape(a::b)]",
        " |  | ",
        "a::b=\"\"",
        "shape | a::b=\"\" | -",
    ),
    ("#[shape(1)]", " |  | Int(1)", "", "shape |  | -"),
    (
        "#[shape(\"text\", key = 2, a::b = 3, word, nested(4))]",
        "word | key=Int(2) | Str(\"text\")",
        "key=\"2\" a::b=\"3\" word=\"\"",
        "shape | key=\"2\" a::b=\"3\" word=\"\" | -",
    ),
    // Literals whose kinds are rendered differently for the two.
    (
        "#[shape(18446744073709551615, wide = 18446744073709551615)]",
        " | wide=Int(-1) | Int(-1)",
        "wide=\"18446744073709551615\"",
        "shape | wide=\"18446744073709551615\" | -",
    ),
    (
        "#[shape(b\"ab\", bytes = b\"ab\")]",
        " | bytes=Int(0) | Int(0)",
        "bytes=\"\"",
        "shape | bytes=\"\" | -",
    ),
];

#[test]
fn every_shape_gives_each_reader_the_same_as_before() {
    for &(shape, native, triggering, member) in SHAPES {
        assert_eq!(native_input(shape), native, "native input of `{shape}`");
        assert_eq!(
            macro_args(shape),
            triggering,
            "macro arguments of `{shape}`"
        );
        assert_eq!(
            macro_member_attr(shape),
            member,
            "member attribute `{shape}`"
        );
    }
}

/// The integer type a `#[repr(..)]` names.
fn repr_int(attribute: &str) -> Option<&'static str> {
    crate::repr::repr_of(&[parse(attribute)]).map(|repr| repr.name())
}

#[test]
fn repr_names_an_integer_type_in_its_list() {
    assert_eq!(repr_int("#[repr(u8)]"), Some("u8"));
    assert_eq!(repr_int("#[repr(i64)]"), Some("i64"));
    assert_eq!(repr_int("#[repr(C, u16)]"), Some("u16"));
    assert_eq!(repr_int("#[repr(C)]"), None);
    assert_eq!(repr_int("#[repr(packed)]"), None);
    assert_eq!(repr_int("#[repr(align(4))]"), None);
    assert_eq!(repr_int("#[repr(transparent)]"), None);
    assert_eq!(repr_int("#[repr]"), None);
    assert_eq!(repr_int("#[repr = \"u8\"]"), None);
    assert_eq!(repr_int("#[repr(\"u8\")]"), None);
    assert_eq!(repr_int("#[other(u8)]"), None);
    assert_eq!(repr_int("#[std::repr(u8)]"), None);
}
