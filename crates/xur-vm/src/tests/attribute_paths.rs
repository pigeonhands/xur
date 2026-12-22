//! An attribute's path picks the native module whose attribute it is.

use std::sync::Arc;

use facet::Facet;
use xur_resolve::{AttrTarget, AttributeKind, DefKind, Namespace, Program, Res};
use xur_span::{MemoryFileLoader, Symbol};

#[derive(Facet, Debug, PartialEq)]
struct Level {
    level: u64,
}

#[derive(Facet, Debug, PartialEq)]
struct Label {
    label: String,
}

/// Loads `src` with `first::mark(level = ..)` for functions and
/// `second::mark(label = ..)` for structs, `first` registering its own
/// before `second` does.
fn load(src: &str) -> (Program, Vec<String>) {
    let registry = Arc::new(xur_std::registry());
    registry
        .module("first")
        .register_attribute::<Level>("mark", AttributeKind::Fn);
    registry
        .module("second")
        .register_attribute::<Label>("mark", AttributeKind::Struct);
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let (program, diags) = Program::load(
        std::path::Path::new("main.xur"),
        Box::new(loader),
        Box::new(registry),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    let messages = diags.into_iter().map(|diag| diag.message).collect();
    (program, messages)
}

fn item(program: &Program, namespace: Namespace, name: &str) -> AttrTarget {
    let resolutions = program.resolutions();
    let root = resolutions.module_defs[program.krate.root.0];
    match resolutions.lookup(root, namespace, Symbol::intern(name)) {
        Some(Res::Def(DefKind::Fn | DefKind::Struct, def)) => AttrTarget::Item(def),
        other => panic!("`{name}` is {other:?}"),
    }
}

#[test]
fn a_written_path_names_the_module_of_the_attribute() {
    let (program, errors) = load(
        "#[first::mark(level = 3)] fn f() {}\n\
         #[second::mark(label = \"s\")] struct S;",
    );
    assert_eq!(errors, [""; 0]);
    let resolutions = program.resolutions();
    assert_eq!(
        resolutions.attribute::<Level>(item(&program, Namespace::Value, "f"), "mark"),
        Some(&Level { level: 3 })
    );
    assert_eq!(
        resolutions.attribute::<Label>(item(&program, Namespace::Type, "S"), "mark"),
        Some(&Label {
            label: "s".to_owned()
        })
    );
}

#[test]
fn an_imported_attribute_is_the_one_the_import_names() {
    let (program, errors) = load("use second::mark;\n#[mark(label = \"s\")] struct S;");
    assert_eq!(errors, [""; 0]);
    assert_eq!(
        program
            .resolutions()
            .attribute::<Label>(item(&program, Namespace::Type, "S"), "mark"),
        Some(&Label {
            label: "s".to_owned()
        })
    );
}

#[test]
fn a_bare_name_not_imported_is_the_first_attribute_registered() {
    let (program, errors) = load("#[mark(level = 4)] fn f() {}");
    assert_eq!(errors, [""; 0]);
    assert_eq!(
        program
            .resolutions()
            .attribute::<Level>(item(&program, Namespace::Value, "f"), "mark"),
        Some(&Level { level: 4 })
    );
    let (_, errors) = load("#[mark(label = \"s\")] struct S;");
    assert_eq!(errors, ["`#[mark]` cannot be put on a struct"]);
}

#[test]
fn a_path_to_a_module_without_the_attribute_is_left_alone() {
    let (program, errors) = load("#[std::mark(level = 3)] fn f() {}");
    assert_eq!(errors, [""; 0]);
    assert_eq!(
        program
            .resolutions()
            .attribute::<Level>(item(&program, Namespace::Value, "f"), "mark"),
        None
    );
}
