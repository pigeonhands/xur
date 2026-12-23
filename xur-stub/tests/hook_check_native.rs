//! The native hook check script, run by the stub preloaded into a host.
#![cfg(all(
    target_os = "linux",
    target_arch = "x86_64",
    feature = "init",
    feature = "hooking",
    feature = "xur-decimal",
    feature = "xur-datetime",
    feature = "xur-re"
))]

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The stub's shared library, in the build's profile directory: the nearest
/// directory above this test's binary that holds it.
fn stub_library() -> PathBuf {
    let test_binary = std::env::current_exe().unwrap();
    test_binary
        .ancestors()
        .map(|directory| directory.join(xur_stub::ELF_LIBRARY_FILE_NAME))
        .find(|library| library.is_file())
        .unwrap_or_else(|| panic!("no stub library above {}", test_binary.display()))
}

#[test]
fn every_case_of_the_native_hook_check_passes() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("example/hook_check/native.xur");
    // A host that outlives the script, which runs on a thread of the stub's;
    // it is stopped as soon as the script has reported.
    let mut host = match Command::new("sleep")
        .arg("120")
        .env("LD_PRELOAD", stub_library())
        .env(xur_stub::SCRIPT_PATH_VARIABLE, &script)
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(host) => host,
        Err(error) => {
            eprintln!("skipping: no host to preload the stub into: {error}");
            return;
        }
    };
    let mut lines = Vec::new();
    let mut summary = None;
    for line in BufReader::new(host.stderr.take().unwrap()).lines() {
        let line = line.unwrap();
        if line.starts_with("hook_check native:") && !line.contains("so far") {
            summary = Some(line.clone());
        }
        // The script's last step, or a script that did not compile.
        let over = line.contains("stub_main returned") || line.contains("compile error(s)");
        lines.push(line);
        if summary.is_some() || over {
            break;
        }
    }
    host.kill().unwrap();
    host.wait().unwrap();
    let output = lines.join("\n");
    let summary = summary.unwrap_or_else(|| panic!("the script never reported:\n{output}"));
    assert!(summary.contains(", 0 failed,"), "{output}");
    let passed = lines
        .iter()
        .filter(|line| line.starts_with("PASS "))
        .count();
    assert_eq!(passed, 16, "{output}");
    assert!(!output.contains("FAIL "), "{output}");
}
