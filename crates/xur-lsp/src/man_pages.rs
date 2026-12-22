//! The manual pages under `doc/man/man7` against the native modules they
//! describe: every function and method the registry provides is named in
//! the page of its module, and every page is of this version.

use std::collections::BTreeMap;
use std::path::Path;

use xur_runtime::doc::{DocFn, dump};

/// The pages by name without the section: `xur.std.fs` and its text, with
/// roff's escapes for hyphens and fonts taken out so names read as written.
fn pages() -> BTreeMap<String, String> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../doc/man/man7");
    let mut pages = BTreeMap::new();
    for entry in std::fs::read_dir(&directory).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_stem().unwrap().to_str().unwrap().to_owned();
        let mut text = std::fs::read_to_string(&path).unwrap();
        // A page that is another's under a second name: `.so man7/<page>`.
        if let Some(included) = text.strip_prefix(".so man7/") {
            text = std::fs::read_to_string(directory.join(included.trim())).unwrap();
        }
        for (escape, plain) in [
            ("\\-", "-"),
            ("\\&", ""),
            ("\\fB", ""),
            ("\\fI", ""),
            ("\\fR", ""),
            ("\\fP", ""),
        ] {
            text = text.replace(escape, plain);
        }
        pages.insert(name, text);
    }
    pages
}

/// The page that documents the module `path`: its own, else that of the
/// nearest module around it.
fn page_of<'a>(pages: &'a BTreeMap<String, String>, path: &str) -> (&'a str, &'a str) {
    let mut segments: Vec<&str> = path.split("::").collect();
    loop {
        let name = format!("xur.{}", segments.join("."));
        if let Some((name, text)) = pages.get_key_value(&name) {
            return (name, text);
        }
        segments.pop();
        assert!(!segments.is_empty(), "no page for `{path}` or a parent");
    }
}

/// Whether `name` is written in `text` as a word of its own.
fn names(text: &str, name: &str) -> bool {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(name).any(|(start, _)| {
        let before = text[..start].chars().next_back();
        let after = text[start + name.len()..].chars().next();
        !before.is_some_and(is_word) && !after.is_some_and(is_word)
    })
}

/// The page of each kind of built-in value's methods.
const BUILTIN_PAGES: &[(&str, &str)] = &[
    ("int", "xur.std.num"),
    ("float", "xur.std.num"),
    ("str", "xur.std.str"),
    ("list", "xur.std.list"),
    ("map", "xur.std.map"),
    ("bytes", "xur.std.bytes"),
    ("ptr", "xur.std.ptr"),
    ("record", "xur.std.record"),
    ("struct", "xur.std.mem"),
];

#[test]
fn every_native_function_is_named_in_the_page_of_its_module() {
    let pages = pages();
    // `std::test` is for the tests of the runtime, not for scripts.
    let tree = dump(&crate::state::registry(), &["std::test"]);
    let missing = std::cell::RefCell::new(Vec::new());
    let check = |page: (&str, &str), owner: &str, function: &DocFn| {
        if !names(page.1, &function.name) {
            let entry = format!("{}.7: {owner}{}", page.0, function.name);
            missing.borrow_mut().push(entry);
        }
    };
    for module in &tree.modules {
        let page = page_of(&pages, &module.path);
        if !page.1.contains(&module.path) {
            let entry = format!("{}.7: the module {}", page.0, module.path);
            missing.borrow_mut().push(entry);
        }
        for function in &module.functions {
            check(page, &format!("{}::", module.path), function);
        }
        for ty in &module.types {
            for function in &ty.functions {
                check(page, &format!("{}::{}::", module.path, ty.name), function);
            }
            for method in &ty.methods {
                check(page, &format!("{}::{}.", module.path, ty.name), method);
            }
        }
    }
    for builtin in &tree.builtins {
        let name = BUILTIN_PAGES
            .iter()
            .find(|(kind, _)| *kind == builtin.name)
            .unwrap_or_else(|| panic!("no page chosen for the methods of `{}`", builtin.name))
            .1;
        let page = (name, pages[name].as_str());
        for method in &builtin.methods {
            check(page, &format!("{}.", builtin.name), method);
        }
    }
    let missing = missing.into_inner();
    assert!(
        missing.is_empty(),
        "{} modules or functions are not in their manual page:\n{}",
        missing.len(),
        missing.join("\n")
    );
}

#[test]
fn every_page_is_of_this_version() {
    let version = format!("\"xur {}\"", env!("CARGO_PKG_VERSION"));
    let stale: Vec<String> = pages()
        .into_iter()
        .filter(|(_, text)| {
            !text
                .lines()
                .next()
                .is_some_and(|title| title.contains(&version))
        })
        .map(|(name, _)| name)
        .collect();
    assert!(stale.is_empty(), "not of {version}: {stale:?}");
}
