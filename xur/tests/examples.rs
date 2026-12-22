//! The examples that load script files with `use` run, through the example
//! runner and (where their paths allow it) on their own.
#![cfg(feature = "cli")]

use std::path::Path;
use std::process::{Command, Output};

/// Runs `xur run` with `arguments` from the repository root.
fn xur_run(arguments: &[&str]) -> Output {
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    Command::new(env!("CARGO_BIN_EXE_xur"))
        .arg("run")
        .args(arguments)
        .current_dir(repository)
        .output()
        .unwrap()
}

#[track_caller]
fn assert_prints(output: &Output, expected_last_line: &str) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert_eq!(stdout.lines().last(), Some(expected_last_line), "{stderr}");
}

#[test]
fn the_imports_example_runs_from_the_example_runner() {
    // The runner is the root script, so `::` is the `example` directory.
    let output = xur_run(&["example", "imports/main.xur"]);
    assert_prints(&output, "[square 9 = 90000 cm2] [ok]");
}

#[test]
fn the_imports_example_names_nothing_from_another_root() {
    // On its own the file is the root script and `::` its own directory,
    // where its `::imports::...` paths lead nowhere.
    let output = xur_run(&["example/imports/main.xur"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        stderr.contains("unresolved import `::imports::util::text`"),
        "{stderr}"
    );
}

#[test]
fn a_file_used_with_self_is_found_from_either_root() {
    let last_line = "back again: Aligned { a: 1, b: 2, c: 3 }";
    assert_prints(&xur_run(&["example/lang/main.xur"]), last_line);
    assert_prints(&xur_run(&["example", "lang/main.xur"]), last_line);
}
