//! Every hook check script, and each example for a Godot game, compiles and
//! type-checks against the stub's modules: the ones for a game are only run
//! in it.
#![cfg(feature = "core")]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use xur_resolve::{ItemIndex, Program};
use xur_span::RealFileLoader;

/// What is wrong with the script at `path`.
fn problems(path: &Path) -> Vec<String> {
    let registry = Arc::new({
        let registry = xur_std::registry();
        xur_stub::register_modules(&registry);
        registry
    });
    let (program, diagnostics) = Program::load(
        path,
        Box::new(RealFileLoader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    let mut problems: Vec<String> = diagnostics
        .iter()
        .map(|diagnostic| diagnostic.message.to_string())
        .collect();
    if problems.is_empty() {
        let items = ItemIndex::new(&program);
        let results = xur_types::check_program(&program, &items, &registry);
        problems.extend(
            results
                .errors
                .iter()
                .map(|error| format!("{:?} at byte {}", error.kind, error.span.start)),
        );
    }
    problems
        .iter()
        .map(|problem| format!("{}: {problem}", path.display()))
        .collect()
}

#[test]
fn every_hook_check_script_compiles() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("example/hook_check");
    let scripts: Vec<PathBuf> = ["native.xur", "sts2.xur", "ror2.xur", "megabonk.xur"]
        .map(|script| directory.join(script))
        .to_vec();
    let problems: Vec<String> = scripts.iter().flat_map(|script| problems(script)).collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn the_examples_for_godot_games_compile() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("example");
    let problems: Vec<String> = ["godot_scene.xur", "sts2/main.xur"]
        .iter()
        .flat_map(|script| problems(&directory.join(script)))
        .collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
