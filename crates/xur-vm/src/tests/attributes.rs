//! Registered attributes, and calling a function from the host.

use super::*;

#[test]
fn a_registered_attribute_parses_and_is_queryable() {
    use facet::Facet;
    use xur_resolve::{AttrTarget, AttributeKind, DefKind, Namespace, Res};
    use xur_span::Symbol;

    // An attribute type authored to match its syntax (name=value fields + a flag).
    #[derive(Facet, Debug, PartialEq)]
    struct Probe {
        level: u64,
        tag: String,
        fast: bool,
    }

    let registry = Arc::new(xur_std::registry());
    registry
        .module("std")
        .register_attribute::<Probe>("probe", AttributeKind::Fn);

    let src = "#[probe(level = 7, tag = \"x\", fast)] fn f() {}";
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let (program, diags) = Program::load(
        std::path::Path::new("main.xur"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:#?}");

    let resolutions = program.resolutions();
    let root = resolutions.module_defs[program.krate.root.0];
    let Some(Res::Def(DefKind::Fn, def)) =
        resolutions.lookup(root, Namespace::Value, Symbol::intern("f"))
    else {
        panic!("no fn f");
    };
    assert_eq!(
        resolutions.attribute::<Probe>(AttrTarget::Item(def), "probe"),
        Some(&Probe {
            level: 7,
            tag: "x".to_owned(),
            fast: true,
        })
    );
}

#[test]
fn inner_attribute_is_collected_on_the_module() {
    use xur_resolve::AttrTarget;
    use xur_runtime::DisableJit;

    let registry = Arc::new(xur_std::registry());
    let src = "#![disable_jit]\nfn main() {}";
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let (program, diags) = Program::load(
        std::path::Path::new("main.xur"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:#?}");

    let resolutions = program.resolutions();
    let root = resolutions.module_defs[program.krate.root.0];
    // The marker parses (zero-field struct) and is queryable on the module.
    assert!(
        resolutions
            .attribute::<DisableJit>(AttrTarget::Module(root), "disable_jit")
            .is_some()
    );
}

#[test]
fn unknown_inner_attribute_is_reported() {
    let registry = Arc::new(xur_std::registry());
    let src = "#![no_such_switch]\nfn main() {}";
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let (_program, diags) = Program::load(
        std::path::Path::new("main.xur"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(
        diags.iter().any(|d| d
            .message
            .contains("unknown top-level attribute `#![no_such_switch]`")),
        "{diags:#?}"
    );
}

#[test]
fn call_fn_passes_arguments() {
    use xur_runtime::{Record, Value};
    use xur_span::Symbol;

    let vm = vm("struct Item { name: str, count: u8 }
        fn describe(item: Item, times: i64) -> str {
            std::fmt::format(\"{} x{}\", item.name, item.count * times)
        }
        fn fails() -> Result<(), str> { Err(\"nope\") }");
    // A record is checked against (and made into) the struct parameter.
    let item = Value::Record(Arc::new(Record::new(vec![
        (Symbol::intern("name"), Value::str("apple")),
        (Symbol::intern("count"), Value::int(3)),
    ])));
    let out = vm
        .call_fn("describe", vec![item, Value::int(2)])
        .unwrap()
        .unwrap();
    assert_eq!(out, Value::str("apple x6"));

    // The wrong number of arguments, a value of the wrong type, or no such
    // function.
    assert!(
        vm.call_fn("describe", vec![Value::int(1)])
            .unwrap()
            .is_err()
    );
    let wrong = vm.call_fn("describe", vec![Value::str("x"), Value::int(1)]);
    assert!(wrong.unwrap().is_err());
    assert!(vm.call_fn("missing", vec![]).is_none());

    // A returned Err is an error, as for main.
    let err = vm.call_fn("fails", vec![]).unwrap().unwrap_err();
    assert!(err.into_message().contains("fails returned an error"));
}

#[test]
fn registered_attributes_take_plain_literals_and_lists_on_fields() {
    use facet::Facet;
    use xur_resolve::{AttrTarget, AttributeKind, DefKind, Namespace, Res};
    use xur_span::Symbol;

    // `#[range(0, 100)]`, `#[range(0.5, 2, step = 0.5)]`: plain literals fill
    // fields in order; a whole number is fine for a float.
    #[derive(Facet, Debug, PartialEq)]
    struct Range {
        min: f64,
        max: f64,
        step: Option<f64>,
    }
    // `#[choices("a", "b")]`: a list field takes the rest.
    #[derive(Facet, Debug, PartialEq)]
    struct Choices {
        values: Vec<String>,
    }

    let registry = Arc::new(xur_std::registry());
    registry
        .module("std")
        .register_attribute::<Range>("range", AttributeKind::Field)
        .register_attribute::<Choices>("choices", AttributeKind::Field);

    let src = "struct S {
            #[range(0, 100)] a: i64,
            b: i64,
            #[range(0.5, 2, step = 0.5)] #[choices(\"x\", \"y\")] c: f64,
        }";
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(MemoryFileLoader::new([("main.xur", src)])),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:#?}");
    let resolutions = program.resolutions();
    let root = resolutions.module_defs[program.krate.root.0];
    let Some(Res::Def(DefKind::Struct, def)) =
        resolutions.lookup(root, Namespace::Type, Symbol::intern("S"))
    else {
        panic!("no struct S");
    };
    let range = |i| resolutions.attribute::<Range>(AttrTarget::Field(def, i), "range");
    assert_eq!(
        range(0),
        Some(&Range {
            min: 0.0,
            max: 100.0,
            step: None
        })
    );
    assert_eq!(range(1), None);
    assert_eq!(
        range(2),
        Some(&Range {
            min: 0.5,
            max: 2.0,
            step: Some(0.5)
        })
    );
    assert_eq!(
        resolutions.attribute::<Choices>(AttrTarget::Field(def, 2), "choices"),
        Some(&Choices {
            values: vec!["x".into(), "y".into()]
        })
    );

    // Too many literals is an error at the attribute.
    let (_, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(MemoryFileLoader::new([(
            "main.xur",
            "struct T { #[range(1, 2, 3, 4)] a: i64 }",
        )])),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(
        diags
            .iter()
            .any(|d| d.message.contains("invalid `#[range]`: too many arguments")),
        "{diags:#?}"
    );
}
