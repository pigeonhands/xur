//! The commands as they are run: what they accept, print and exit with.
#![cfg(feature = "cli")]

mod common;

use clap::Parser;
use common::{TempDir, stderr, stdout, xur};

const TWO_FUNCTIONS: &str = "\
fn other() { std::io::println(\"other\"); }
fn main() { std::io::println(\"main\"); }
";

#[test]
fn run_starts_at_the_entry_function_named() {
    let dir = TempDir::new("run-entry");
    let output = xur(&dir.0, &["run", "--entry", "other", "-"], TWO_FUNCTIONS);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "other\n");

    let output = xur(&dir.0, &["run", "--entry", "missing", "-"], TWO_FUNCTIONS);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("no function `missing`"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn run_prints_the_error_of_a_thread_nothing_joins() {
    let dir = TempDir::new("run-thread-error");
    let program = "\
fn main() {
    std::thread::spawn(|| 1 / 0);
    std::thread::sleep(1000);
}
";
    let output = xur(&dir.0, &["run", "-"], program);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stderr(&output),
        "error in a thread nothing joined: attempt to divide by zero (at <stdin>:2:27)\n"
    );
}

#[test]
fn run_checked_can_be_strict() {
    let dir = TempDir::new("run-strict");
    let program = "fn main() { let mixed = [1, \"a\"]; }\n";
    let output = xur(&dir.0, &["run", "--checked", "-"], program);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stderr(&output), "");
    let output = xur(&dir.0, &["run", "--checked", "--strict", "-"], program);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stderr(&output).contains("Warning"), "{}", stderr(&output));
}

#[test]
fn check_reads_a_program_from_stdin() {
    let dir = TempDir::new("check-stdin");
    dir.write("helpers.xur", "pub fn double(n: i64) -> i64 { n * 2 }");
    let output = xur(
        &dir.0,
        &["check", "-"],
        "use ::helpers;\nfn main() { helpers::double(1); }\n",
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "no type errors in `<stdin>`\n");

    let output = xur(
        &dir.0,
        &["check", "-"],
        "fn main() { let n: i64 = \"one\"; }\n",
    );
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("<stdin>:1:26"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn debug_commands_read_stdin_and_directories() {
    let dir = TempDir::new("debug-inputs");
    let program = "fn main() { let n = 1; }\n";
    dir.write("project/main.xur", program);
    for stage in ["tokens", "ast", "resolve", "bytecode"] {
        let from_stdin = xur(&dir.0, &["debug", stage, "-"], program);
        assert!(
            from_stdin.status.success(),
            "{stage}: {}",
            stderr(&from_stdin)
        );
        assert!(!stdout(&from_stdin).is_empty(), "{stage}");
        let from_directory = xur(&dir.0, &["debug", stage, "project"], "");
        assert!(
            from_directory.status.success(),
            "{stage}: {}",
            stderr(&from_directory)
        );
        // Positions name the file, so only the listings that have none
        // are the same for both.
        if stage == "bytecode" {
            assert_eq!(stdout(&from_stdin), stdout(&from_directory));
        }
    }
}

#[test]
fn debug_api_lists_the_native_modules() {
    let dir = TempDir::new("debug-api");
    let output = xur(&dir.0, &["debug", "api"], "");
    assert!(output.status.success(), "{}", stderr(&output));
    let listing = stdout(&output);
    assert!(listing.contains("\nmodule std::fs\n"), "{listing}");
    assert!(
        listing.contains("\n    fn read_to_string(path: str) -> Result<str, Error>\n"),
        "{listing}"
    );

    let output = xur(&dir.0, &["debug", "api", "--json"], "");
    assert!(output.status.success(), "{}", stderr(&output));
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let modules = json["modules"].as_array().unwrap();
    assert!(modules.iter().any(|module| module["path"] == "std::fs"));
}

#[test]
fn lsp_accepts_the_stdio_flag_editors_pass() {
    let cli = xur::cli::Cli::try_parse_from(["xur", "lsp", "--stdio"]);
    assert!(matches!(
        cli.map(|cli| cli.command),
        Ok(xur::cli::Command::Lsp { .. })
    ));
}

/// The lines the REPL prints for `input`, without its banner.
fn repl(name: &str, input: &str) -> (Vec<String>, String) {
    let dir = TempDir::new(name);
    let output = xur(&dir.0, &["repl"], input);
    let errors = stderr(&output);
    assert!(output.status.success(), "{errors}");
    let lines = stdout(&output).lines().skip(1).map(str::to_owned).collect();
    (lines, errors)
}

#[test]
fn the_repl_evaluates_a_line_that_ends_in_a_comment() {
    let (lines, errors) = repl("repl-comment", "1 + 1 // note\n");
    assert_eq!(lines, ["2"], "{errors}");
}

#[test]
fn the_repl_recurses_as_deeply_as_a_program_run_from_a_file() {
    let (lines, errors) = repl(
        "repl-depth",
        // Each level calls back in through a native method, which takes
        // native stack.
        "fn depth(n: i64) -> i64 { if n == 0 { 0 } else { [n].map(|m| depth(m - 1))[0] + 1 } }\ndepth(4000)\n",
    );
    assert_eq!(lines, ["4000"], "{errors}");
}

#[test]
fn the_repl_shows_what_a_line_printed_before_its_value() {
    let (lines, errors) = repl("repl-flush", "std::io::print(\"a\");\n1 + 1\n");
    assert_eq!(lines, ["a2"], "{errors}");
}

#[test]
fn the_repl_keeps_an_item_written_with_an_attribute() {
    let (lines, errors) = repl(
        "repl-attribute",
        "#[repr(u8)] enum Level { Low = 1, High = 2 }\nLevel::High as u8\n",
    );
    assert_eq!(lines, ["2"], "{errors}");
}

#[cfg(unix)]
#[test]
fn ctrl_c_stops_a_running_program_with_an_error() {
    use std::process::Command;
    use std::time::{Duration, Instant};

    let dir = TempDir::new("run-interrupt");
    let program =
        "fn main() { std::io::println(\"started\"); let n = 0; while true { n += 1; } }\n";
    let mut child = common::spawn_xur(&dir.0, &["run", "-"], program);
    // Give the program time to start its loop.
    std::thread::sleep(Duration::from_millis(1500));
    let interrupted = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(interrupted.success());

    let deadline = Instant::now() + Duration::from_secs(20);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            child.kill().unwrap();
            panic!("the program kept running after the interrupt");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let output = child.wait_with_output().unwrap();
    // It ended by reporting the interrupt, not by being killed by it.
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(stdout(&output), "started\n");
    assert!(
        stderr(&output).contains("interrupted"),
        "{}",
        stderr(&output)
    );
}

/// In a terminal, what a line prints without a newline is on screen before
/// the next prompt. Needs `script` to give the REPL a terminal.
#[cfg(unix)]
#[test]
fn the_repl_flushes_what_a_line_printed_before_prompting_again() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    let repl = format!("{} repl", env!("CARGO_BIN_EXE_xur"));
    let terminal = Command::new("script")
        .args(["-qec", &repl, "/dev/null"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut terminal) = terminal else {
        eprintln!("skipped: `script` is not installed");
        return;
    };
    let mut input = terminal.stdin.take().unwrap();
    for line in ["std::io::print(\"shown\");\n", ":quit\n"] {
        input.write_all(line.as_bytes()).unwrap();
        input.flush().unwrap();
        std::thread::sleep(Duration::from_millis(700));
    }
    drop(input);
    let output = terminal.wait_with_output().unwrap();
    let screen = stdout(&output);
    // Between the first prompt and the second: the line as typed, then
    // what it printed.
    let after_first_prompt = screen.split("xur> ").nth(1).unwrap_or_default();
    let printed = after_first_prompt.rsplit('\n').next().unwrap_or_default();
    assert!(printed.starts_with("shown"), "{screen:?}");
}
