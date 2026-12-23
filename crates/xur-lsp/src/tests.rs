//! The server's analyses, run on programs loaded from memory.
//!
//! Cross-file analysis for static-string `std::import`s: a
//! `const m = std::import("./other.xur")` makes `m::Item` resolve into
//! `other.xur`, so navigation and completion reach across files. Hover and
//! inlay hints show the types `xur-types` infers.

use super::*;
use crate::diagnostics::group_diagnostics;
use crate::state::AnalysisState;
use crate::util::position_to_offset;
use crate::{completion, hover, inlay};
use std::path::Path;
use xur_resolve::Program;
use xur_span::{MemoryFileLoader, SourceFile, SourceMap, Span};

/// The file of `source_map` that `uri` names.
fn find_file_by_uri<'a>(source_map: &'a SourceMap, uri: &Url) -> Option<&'a Arc<SourceFile>> {
    let path = uri.to_file_path().ok()?;
    source_map.file_by_name(path.to_str()?)
}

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

fn load(files: &[(&str, &str)]) -> AnalysisState {
    let loader = Box::new(MemoryFileLoader::new(files.iter().copied()));
    let registry = Arc::new(crate::state::registry());
    let natives = Box::new(Arc::clone(&registry));
    let (program, _diags) = Program::load(
        Path::new(files[0].0),
        loader,
        natives,
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    AnalysisState::new(program, registry)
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
    let state = load(&[
        (
            "/proj/main.xur",
            "const math = std::import(\"./math.xur\");\n\
             fn f() -> math::MathError { math::MathError::Overflow }\n",
        ),
        ("/proj/math.xur", MATH),
    ]);

    // `math::MathError` in the return type jumps to the enum in math.xur.
    let at = offset_of(&state.program, "main.xur", "math::MathError {");
    let loc = definition_at(&state, at).expect("goto resolves");
    assert!(
        loc.uri.as_str().ends_with("math.xur"),
        "expected math.xur, got {}",
        loc.uri
    );
    assert_eq!(text_at(&state.program, &loc), "MathError");

    // A nested `math::MathError::Overflow` path jumps to the variant.
    let at = offset_of(&state.program, "main.xur", "math::MathError::Overflow");
    let loc = definition_at(&state, at).expect("goto resolves");
    assert!(loc.uri.as_str().ends_with("math.xur"));
    assert_eq!(text_at(&state.program, &loc), "Overflow");
}

#[test]
fn goto_definition_on_the_module_alias_opens_the_file() {
    let state = load(&[
        (
            "/proj/main.xur",
            "const math = std::import(\"./math.xur\");\nfn f() { math::add(1, 2); }\n",
        ),
        ("/proj/math.xur", MATH),
    ]);
    // The cursor on `math` of `math::add` resolves the whole path to `add`.
    let at = offset_of(&state.program, "main.xur", "math::add");
    let loc = definition_at(&state, at).expect("goto resolves");
    assert!(loc.uri.as_str().ends_with("math.xur"));
    assert_eq!(text_at(&state.program, &loc), "add");
}

#[test]
fn completion_offers_only_public_items_of_an_imported_module() {
    let state = load(&[
        (
            "/proj/main.xur",
            "const math = std::import(\"./math.xur\");\nfn f() { let e = math:: }\n",
        ),
        ("/proj/math.xur", MATH),
    ]);
    let items = completions(
        &state,
        &uri("/proj/main.xur"),
        Some("    let e = math::"),
        None,
    );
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
    let registry = Arc::new(crate::state::registry());
    let natives = Box::new(Arc::clone(&registry));
    let (program, diags) = Program::load(
        Path::new("/proj/main.xur"),
        loader,
        natives,
        Some(xur_std::PRELUDE),
    )
    .unwrap();

    let state = AnalysisState::new(program, registry);
    let program = &state.program;
    let grouped = group_diagnostics(&state, &diags);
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

/// The analysis of the single file `/proj/main.xur` with `src`.
fn analyze(src: &str) -> AnalysisState {
    let registry = Arc::new(crate::state::registry());
    let loader = Box::new(MemoryFileLoader::new([("/proj/main.xur", src)]));
    let natives = Box::new(Arc::clone(&registry));
    let (program, _) = Program::load(
        Path::new("/proj/main.xur"),
        loader,
        natives,
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    AnalysisState::new(program, registry)
}

/// The hover text at the first `needle` in main.xur, `at` bytes into it.
fn hover_text(state: &AnalysisState, needle: &str, at: usize) -> String {
    let offset = offset_of(&state.program, "main.xur", needle) + at;
    let (text, _) = hover::hover_at(state, offset).expect("a hover");
    text
}

/// Each inlay hint in main.xur as the source text up to it and its label:
/// `("    let s", ": str")`.
fn hints(state: &AnalysisState) -> Vec<(String, String)> {
    hints_in(state, &uri("/proj/main.xur"))
}

/// [`hints`] for the file `main`.
fn hints_in(state: &AnalysisState, main: &Url) -> Vec<(String, String)> {
    let main = main.clone();
    let sf = find_file_by_uri(&state.program.krate.source_map, &main).unwrap();
    let hints = inlay::inlay_hints(state, &main).unwrap();
    hints
        .into_iter()
        .map(|h| {
            let offset = position_to_offset(sf, h.position).unwrap() - sf.start;
            let line_start = sf.src[..offset].rfind('\n').map_or(0, |i| i + 1);
            let label = match h.label {
                InlayHintLabel::String(s) => s,
                InlayHintLabel::LabelParts(_) => unreachable!(),
            };
            (sf.src[line_start..offset].to_owned(), label)
        })
        .collect()
}

#[track_caller]
fn assert_hint(hints: &[(String, String)], before: &str, label: &str) {
    assert!(
        hints
            .iter()
            .any(|(text, l)| text.trim_start().ends_with(before) && l == label),
        "no hint `{label}` after `{before}` in {hints:#?}"
    );
}

#[test]
fn hover_on_a_user_method_shows_its_signature() {
    let state = analyze(
        "struct P { x: i64 }\n\
         impl P { fn doubled(self) -> i64 { self.x * 2 } }\n\
         fn main() { let p = P { x: 3 }; p.doubled(); }\n",
    );
    assert_eq!(
        hover_text(&state, "p.doubled", 2),
        "```xur\nfn P.doubled() -> i64\n```"
    );
}

#[test]
fn hover_shows_a_parameter_for_the_remaining_arguments() {
    use xur_runtime::Rest;
    let registry = Arc::new(crate::state::registry());
    registry.module("demo").named_function(
        "sum",
        &["first", "others"],
        |first: i64, others: Rest<i64>| first + others.0.len() as i64,
    );
    let src = "fn main() { demo::sum(1, 2, 3); }\n";
    let (program, _diags) = Program::load(
        Path::new("/proj/main.xur"),
        Box::new(MemoryFileLoader::new([("/proj/main.xur", src)])),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    let state = AnalysisState::new(program, registry);
    let text = hover_text(&state, "sum", 0);
    assert!(
        text.contains("fn demo::sum(first: i64, ..others: i64) -> i64"),
        "{text}"
    );
}

#[test]
fn hover_on_a_generic_method_fills_in_the_receiver() {
    let state = analyze(
        "fn main() {\n    let o = Some(\"a\");\n    let n = o.unwrap().len();\n    let m = o.map(|s| s.len());\n}\n",
    );
    assert_eq!(
        hover_text(&state, "unwrap()", 0),
        "```xur\nfn Option<str>.unwrap() -> str\n```"
    );
    assert_eq!(
        hover_text(&state, "len();", 0),
        "```xur\nfn str.len() -> i64\n```"
    );
    assert_eq!(
        hover_text(&state, "map(", 0),
        "```xur\nfn Option<str>.map(f: fn(str) -> i64) -> Option<i64>\n```"
    );
}

#[test]
fn hover_on_variables_and_fields_shows_their_types() {
    let state = analyze(
        "struct User { name: str }\n\
         fn main() { let u = User { name: \"a\" }; let shout = u.name.to_upper(); }\n",
    );
    assert_eq!(
        hover_text(&state, "shout", 0),
        "```xur\nlet shout: str\n```"
    );
    assert_eq!(hover_text(&state, "u.name", 0), "```xur\nlet u: User\n```");
    assert_eq!(
        hover_text(&state, "name.to_upper", 0),
        "```xur\nUser.name: str\n```"
    );
}

#[test]
fn inlay_hints_show_types_through_method_chains() {
    let state = analyze(
        "struct Item { price: f64 }\n\
         fn total(items: [Item]) -> f64 {\n\
         \x20   let prices = items.map(|item| item.price);\n\
         \x20   let first = prices.first();\n\
         \x20   let value = first.unwrap_or(0.0);\n\
         \x20   for p in prices {}\n\
         \x20   match first { Some(found) => found, None => value }\n\
         }\n",
    );
    let hints = hints(&state);
    assert_hint(&hints, "let prices", ": [f64]");
    assert_hint(&hints, "|item", ": Item");
    assert_hint(&hints, "let first", ": Option<f64>");
    assert_hint(&hints, "let value", ": f64");
    assert_hint(&hints, "for p", ": f64");
    assert_hint(&hints, "Some(found", ": f64");
    // `unwrap_or`'s parameter is named `default`.
    assert_hint(&hints, "first.unwrap_or(", "default: ");
}

#[test]
fn inlay_hints_skip_written_types_and_self_describing_arguments() {
    let state = analyze(
        "fn area(width: i64, height: i64) -> i64 { width * height }\n\
         fn main() {\n\
         \x20   let width: i64 = 2;\n\
         \x20   let a = area(width, 3);\n\
         }\n",
    );
    let hints = hints(&state);
    assert!(
        !hints.iter().any(|(text, _)| text.ends_with("let width")),
        "a written type got a hint: {hints:#?}"
    );
    assert!(
        !hints.iter().any(|(_, label)| label == "width: "),
        "an argument named like its parameter got a hint: {hints:#?}"
    );
    assert_hint(&hints, "area(width, ", "height: ");
    assert_hint(&hints, "let a", ": i64");
}

#[test]
fn inlay_hints_label_lines_of_a_split_chain() {
    let state = analyze(
        "fn main() {\n\
         \x20   let n = \"a,b\"\n\
         \x20       .split(\",\")\n\
         \x20       .len();\n\
         }\n",
    );
    let hints = hints(&state);
    assert_hint(&hints, ".split(\",\")", " [str]");
}

/// The member completions where `|` marks the cursor in `src`, as
/// `(label, detail)`.
fn member_items(src: &str) -> Vec<(String, String)> {
    let offset = src.find('|').expect("a cursor");
    let src = src.replacen('|', "", 1);
    let start = completion::member_start(&src, offset).expect("a member is being typed");
    completion::member_placeholder_texts(&src, start, offset)
        .into_iter()
        .find_map(|text| {
            let state = analyze(&text);
            let file = state.file(&uri("/proj/main.xur"))?;
            completion::member_completions(&state, file.start + start)
        })
        .expect("member completions")
        .into_iter()
        .map(|item| (item.label, item.detail.unwrap_or_default()))
        .collect()
}

#[track_caller]
fn assert_member(items: &[(String, String)], label: &str, detail: &str) {
    assert!(
        items.iter().any(|(l, d)| l == label && d == detail),
        "no member `{label}`: `{detail}` in {items:#?}"
    );
}

#[test]
fn member_start_finds_the_name_after_a_dot() {
    assert_eq!(completion::member_start("a.", 2), Some(2));
    assert_eq!(completion::member_start("a.ma", 4), Some(2));
    assert_eq!(completion::member_start("a .b", 4), Some(3));
    assert_eq!(completion::member_start("0..", 3), None);
    assert_eq!(completion::member_start("let x", 5), None);
}

#[test]
fn completes_methods_of_a_generic_receiver() {
    let items = member_items("fn main() { let o = Some(\"a\"); o.| }");
    assert_member(&items, "unwrap", "fn() -> str");
    assert_member(&items, "map", "fn(f: fn(str) -> _) -> Option<_>");
    assert_member(&items, "is_some", "fn() -> bool");
    // A partly typed name completes the same members.
    let items = member_items("fn main() { let o = Some(1); o.un| }");
    assert_member(&items, "unwrap", "fn() -> i64");
}

#[test]
fn completes_when_more_statements_follow() {
    let items = member_items(
        "fn main() {\n    let s = \"text\";\n    let n = s.|\n    let after = 2;\n}\n",
    );
    assert_member(&items, "len", "fn() -> i64");
    assert!(items.iter().any(|(l, _)| l == "split"), "{items:#?}");
}

#[test]
fn completes_fields_and_methods_of_structs_and_chains() {
    let items = member_items(
        "struct User { name: str, age: u32 }\n\
         impl User { fn greet(self, other: str) -> str { other } fn new() -> User { User { name: \"\", age: 0 } } }\n\
         fn main() { let u = User::new(); u.| }",
    );
    assert_member(&items, "name", "str");
    assert_member(&items, "age", "u32");
    assert_member(&items, "greet", "fn(other: str) -> str");
    assert!(
        !items.iter().any(|(l, _)| l == "new"),
        "a constructor was offered as a method: {items:#?}"
    );

    let items = member_items("fn main() { \"a,b\".split(\",\").| }");
    assert_member(&items, "first", "fn() -> Option<str>");
    assert_member(&items, "len", "fn() -> i64");
}

#[test]
fn completes_methods_of_native_types() {
    let items = member_items(
        "fn main() -> Result<()> {\n    let resp = std::http::get(\"u\")?;\n    resp.|\n    Ok(())\n}\n",
    );
    assert_member(&items, "status", "fn() -> i64");
    assert_member(&items, "header", "fn(name: str) -> Option<str>");
}

#[test]
fn the_inference_example_shows_what_its_comments_say() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../example/lang/inference.xur")
        .canonicalize()
        .unwrap();
    let registry = Arc::new(crate::state::registry());
    let natives = Box::new(Arc::clone(&registry));
    let (program, _) = Program::load(
        &path,
        Box::new(xur_span::RealFileLoader),
        natives,
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    let state = AnalysisState::new(program, registry);
    let hints = hints_in(&state, &Url::from_file_path(&path).unwrap());
    for (before, label) in [
        ("let prices", ": [f64]"),
        ("|item", ": Item"),
        ("for p", ": f64"),
        ("Some(current", ": Item"),
        ("let total", ": f64"),
        ("let note", ": Option<str>"),
        ("let length", ": i64"),
        ("let shout", ": Option<str>"),
        ("let cheapest", ": Item"),
        ("let price", ": f64"),
        (".split(\",\")", " [str]"),
        ("let (name", ": str"),
        ("count", ": i64"),
    ] {
        assert_hint(&hints, before, label);
    }
}

/// The `.xur` files under `dir`, recursively.
fn xur_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            xur_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "xur") {
            out.push(path);
        }
    }
}

#[cfg(feature = "stub")]
#[test]
fn the_stub_examples_resolve_and_type_check_against_the_stubs_modules() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../xur-stub/example");
    let mut files = Vec::new();
    xur_files(&root, &mut files);
    assert!(
        !files.is_empty(),
        "no stub examples under {}",
        root.display()
    );
    let mut errors = Vec::new();
    for file in files {
        let registry = Arc::new(crate::state::registry());
        let natives = Box::new(Arc::clone(&registry));
        let (program, diags) = Program::load(
            &file,
            Box::new(xur_span::RealFileLoader),
            natives,
            Some(xur_std::PRELUDE),
        )
        .unwrap();
        for diag in diags {
            if diag.level == xur_errors::Level::Error {
                errors.push(format!("{}: {}", file.display(), diag.message));
            }
        }
        // And they're free of type errors.
        let state = crate::state::AnalysisState::new(program, registry);
        let cx = xur_types::DisplayCx {
            resolutions: state.program.resolutions(),
            natives: &state.registry,
        };
        let source_map = &state.program.krate.source_map;
        for error in &state.types.errors {
            let source = source_map.lookup_file(error.span.start);
            let lc = source.line_col(error.span.start);
            errors.push(format!(
                "{}:{}:{}: {}",
                source.name,
                lc.line,
                lc.col,
                error.kind.message(&cx)
            ));
        }
    }
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

#[cfg(feature = "stub")]
#[test]
fn hover_describes_stub_functions() {
    let state = analyze("use std::stub::hooking;\nfn main() { hooking::by_name; }\n");
    let text = hover_text(&state, "by_name", 0);
    assert!(text.contains("by_name"), "{text}");
}

#[cfg(feature = "stub")]
#[test]
fn hover_on_a_managed_method_call_shows_what_it_takes_and_returns() {
    let state = analyze(
        "use std::stub::coreclr;\n\
         fn read(getter: coreclr::MethodPtr) { getter.call(1, true); }\n\
         fn main() {}\n",
    );
    let text = hover_text(&state, "getter.call", 7);
    assert!(text.contains("MethodPtr.call(..args: "), "{text}");
    assert!(text.contains("-> i64"), "{text}");
}

#[test]
fn type_errors_are_published_with_the_resolvers_diagnostics() {
    let state = analyze("fn main() {\n    let n: i64 = \"one\";\n    \"a\".lne();\n}\n");
    let diags = state.type_diagnostics();
    let grouped = group_diagnostics(&state, &diags);
    let file_diags = grouped
        .get(&uri("/proj/main.xur"))
        .expect("diagnostics on main.xur");
    let shown: Vec<_> = file_diags
        .iter()
        .map(|d| {
            assert_eq!(d.severity, Some(DiagnosticSeverity::ERROR));
            (d.range.start.line, d.message.as_str())
        })
        .collect();
    assert_eq!(
        shown,
        [
            (1, "expected `i64`, found `str`"),
            (
                2,
                "no method `lne` on `str`\nnote: a method with a similar name exists: `len`"
            ),
        ]
    );
}
