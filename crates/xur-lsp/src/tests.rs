//! Cross-file analysis for static-string `std::import`s: a
//! `const m = std::import("./other.xur")` makes `m::Item` resolve into
//! `other.xur`, so navigation and completion reach across files.

use super::*;
use std::path::Path;
use xur_span::MemoryFileLoader;

/// The module the example `example/lang/main.xur` imports, trimmed to the
/// public and private items the tests exercise.
const MATH: &str = "\
pub enum MathError { DivideByZero Overflow }
pub fn add(a: u32, b: u32) -> u32 { a + b }
pub fn div(a: u32, b: u32) -> Result<u32, MathError> {
if b == 0 { Err(MathError::DivideByZero) } else { Ok(a / b) }
}
fn secret() {}
";

fn load(files: &[(&str, &str)]) -> Program {
    let loader = Box::new(MemoryFileLoader::new(files.iter().copied()));
    let registry = Arc::new(xur_std::registry());
    let natives = Box::new(Arc::clone(&registry));
    let (program, _diags) = Program::load(
        Path::new(files[0].0),
        loader,
        natives,
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    program
}

/// The global offset of the first occurrence of `needle` in the file whose
/// name ends with `file`.
fn offset_of(program: &Program, file: &str, needle: &str) -> usize {
    let sf = program
        .krate
        .source_map
        .files()
        .iter()
        .find(|f| f.name.ends_with(file))
        .unwrap_or_else(|| panic!("no file ending `{file}`"));
    let pos = sf
        .src
        .find(needle)
        .unwrap_or_else(|| panic!("`{needle}` not in `{file}`"));
    sf.start + pos
}

/// The source text the location points at.
fn text_at(program: &Program, loc: &Location) -> String {
    let sm = &program.krate.source_map;
    let sf = find_file_by_uri(sm, &loc.uri).expect("located file");
    let start = position_to_offset(sf, loc.range.start).unwrap();
    let end = position_to_offset(sf, loc.range.end).unwrap();
    sm.slice(Span { start, end }).to_owned()
}

fn uri(path: &str) -> Url {
    Url::from_file_path(path).unwrap()
}

#[test]
fn goto_definition_jumps_into_imported_file() {
    let program = load(&[
        (
            "/proj/main.xur",
            "const math = std::import(\"./math.xur\");\n\
             fn f() -> math::MathError { math::MathError::Overflow }\n",
        ),
        ("/proj/math.xur", MATH),
    ]);

    // `math::MathError` in the return type jumps to the enum in math.xur.
    let at = offset_of(&program, "main.xur", "math::MathError {");
    let loc = definition_at(&program, at).expect("goto resolves");
    assert!(
        loc.uri.as_str().ends_with("math.xur"),
        "expected math.xur, got {}",
        loc.uri
    );
    assert_eq!(text_at(&program, &loc), "MathError");

    // A nested `math::MathError::Overflow` path jumps to the variant.
    let at = offset_of(&program, "main.xur", "math::MathError::Overflow");
    let loc = definition_at(&program, at).expect("goto resolves");
    assert!(loc.uri.as_str().ends_with("math.xur"));
    assert_eq!(text_at(&program, &loc), "Overflow");
}

#[test]
fn goto_definition_on_the_module_alias_opens_the_file() {
    let program = load(&[
        (
            "/proj/main.xur",
            "const math = std::import(\"./math.xur\");\nfn f() { math::add(1, 2); }\n",
        ),
        ("/proj/math.xur", MATH),
    ]);
    // The cursor on `math` of `math::add` resolves the whole path to `add`.
    let at = offset_of(&program, "main.xur", "math::add");
    let loc = definition_at(&program, at).expect("goto resolves");
    assert!(loc.uri.as_str().ends_with("math.xur"));
    assert_eq!(text_at(&program, &loc), "add");
}

#[test]
fn completion_offers_only_public_items_of_an_imported_module() {
    let program = load(&[
        (
            "/proj/main.xur",
            "const math = std::import(\"./math.xur\");\nfn f() { let e = math:: }\n",
        ),
        ("/proj/math.xur", MATH),
    ]);
    let items = completions(&program, &uri("/proj/main.xur"), Some("    let e = math::"));
    let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
    assert!(
        labels.contains(&"MathError"),
        "missing MathError: {labels:?}"
    );
    assert!(labels.contains(&"add"), "missing add: {labels:?}");
    assert!(labels.contains(&"div"), "missing div: {labels:?}");
    // `secret` is private, so a `math::secret` path is rejected; it must
    // not be offered.
    assert!(
        !labels.contains(&"secret"),
        "private item offered: {labels:?}"
    );
}

#[test]
fn missing_import_is_diagnosed_at_the_path_literal() {
    let loader = Box::new(MemoryFileLoader::new([(
        "/proj/main.xur",
        "const gone = std::import(\"./gone.xur\");\n",
    )]));
    let registry = Arc::new(xur_std::registry());
    let natives = Box::new(Arc::clone(&registry));
    let (program, diags) = Program::load(
        Path::new("/proj/main.xur"),
        loader,
        natives,
        Some(xur_std::PRELUDE),
    )
    .unwrap();

    let grouped = group_diagnostics(&program.krate.source_map, &diags);
    let main = uri("/proj/main.xur");
    let file_diags = grouped.get(&main).expect("diagnostic on main.xur");
    assert_eq!(file_diags.len(), 1);
    let diag = &file_diags[0];
    assert!(
        diag.message.contains("gone.xur"),
        "message: {}",
        diag.message
    );
    // The range covers the `"./gone.xur"` string literal.
    let sf = find_file_by_uri(&program.krate.source_map, &main).unwrap();
    let start = position_to_offset(sf, diag.range.start).unwrap();
    let end = position_to_offset(sf, diag.range.end).unwrap();
    assert_eq!(
        program.krate.source_map.slice(Span { start, end }),
        "\"./gone.xur\""
    );
}

#[test]
fn hover_on_a_user_method_shows_its_signature() {
    // A user `impl` method called on a local-variable receiver: exercises
    // both local-type inference (the receiver `p`) and user-method
    // resolution (`DefKind::Fn`), which previously yielded no hover.
    let program = load(&[(
        "/proj/main.xur",
        "struct P { x: i64 }\n\
         impl P { fn doubled(self) -> i64 { self.x * 2 } }\n\
         fn main() { let p = P { x: 3 }; p.doubled(); }\n",
    )]);
    let items = xur_bytecode::ItemIndex::new(&program);
    let registry = xur_std::registry();
    let resolutions = program.resolutions();
    let sm = &program.krate.source_map;

    // Land the cursor on `doubled` in `p.doubled()`.
    let offset = offset_of(&program, "main.xur", "p.doubled") + 2;
    let mc = super::hints::method_at_offset(&program, &items, &registry, offset)
        .expect("a method call at the offset");
    assert_eq!(mc.method_name, "doubled");
    let ty = mc.receiver_ty.as_ref().expect("an inferred receiver type");
    let sig = super::hints::method_hover(ty, &mc.method_name, resolutions, &items, &registry, sm)
        .expect("a method signature");
    assert!(
        sig.contains("doubled") && sig.contains("i64"),
        "signature was: {sig}"
    );
}
