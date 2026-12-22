//! A program that is not a file on disk (`xur run -`, the REPL) loads
//! script files from the working directory, which is its project root.
#![cfg(feature = "cli")]

mod common;

use std::path::Path;
use std::process::Output;

use common::{TempDir, xur};

/// Runs `xur run -` in `directory` with `program` on standard input.
fn run_stdin(directory: &Path, program: &str) -> Output {
    xur(directory, &["run", "-"], program)
}

#[test]
fn a_program_from_stdin_uses_and_imports_files_of_the_working_directory() {
    let dir = TempDir::new("run-stdin");
    dir.write("helpers.xur", "pub fn double(n: i64) -> i64 { n * 2 }");
    dir.write(
        "lib/math.xur",
        "use ::helpers;\npub fn quad(n: i64) -> i64 { helpers::double(helpers::double(n)) }",
    );
    let output = run_stdin(
        &dir.0,
        r#"use ::helpers;
use self::lib::math as m;
const imported = std::import("./lib/math.xur");
fn main() {
    let dynamic = std::import("lib/" + "math.xur");
    std::io::println("{} {} {} {}", helpers::double(4), m::quad(1), imported::quad(2), dynamic.quad(3));
}
"#,
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "8 4 8 12\n");
}

#[test]
fn a_missing_file_used_from_stdin_is_reported_in_stdin() {
    let dir = TempDir::new("run-stdin-missing");
    let output = run_stdin(&dir.0, "use ::nowhere;\nfn main() {}\n");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("unresolved import `::nowhere`"), "{stderr}");
    assert!(stderr.contains("<stdin>:1:7"), "{stderr}");
}

#[test]
fn the_repl_uses_files_of_the_working_directory() {
    let dir = TempDir::new("repl-use");
    dir.write("helpers.xur", "pub fn double(n: i64) -> i64 { n * 2 }");
    dir.write(
        "lib/math.xur",
        "use ::helpers;\npub fn quad(n: i64) -> i64 { helpers::double(helpers::double(n)) }",
    );
    let output = xur(
        &dir.0,
        &["repl"],
        "use ::helpers;\nhelpers::double(4)\nuse self::lib::math as m;\nm::quad(5)\n",
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let values: Vec<_> = stdout
        .lines()
        .filter(|line| *line == "8" || *line == "20")
        .collect();
    assert_eq!(values, ["8", "20"], "{stdout}\n{stderr}");
}
