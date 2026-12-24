//! The stub's constructor, in a host the library is preloaded into.
#![cfg(all(target_os = "linux", feature = "init"))]

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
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
fn the_constructor_starts_the_stub_in_a_host_it_is_preloaded_into() {
    let library = stub_library();
    let missing_scripts = std::env::temp_dir().join(format!("no-scripts-{}", std::process::id()));
    let output = Command::new("true")
        .env("LD_PRELOAD", &library)
        .env(xur_stub::SCRIPT_PATH_VARIABLE, &missing_scripts)
        .output()
        .unwrap();
    assert!(output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("[xur-stub] init"), "{stderr}");
    // It looked for the scripts it was pointed at.
    assert!(stderr.contains("not found"), "{stderr}");
}

/// Whether the stub starts in a program of the file name `program`, with
/// `XUR_SKIP_LOAD` as given.
fn starts_in(program: &str, skipped_programs: Option<&str>) -> bool {
    let folder =
        std::env::temp_dir().join(format!("xur-skip-load-{}-{program}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let executable = folder.join(program);
    // Copied by another process: one that another test starts meanwhile would
    // inherit this one's open file, and a file open for writing can't be run.
    let copied = Command::new("cp")
        .arg("/bin/sleep")
        .arg(&executable)
        .status();
    assert!(copied.unwrap().success());
    let mut command = Command::new(&executable);
    command
        .arg("0")
        .env("LD_PRELOAD", stub_library())
        .env(xur_stub::SCRIPT_PATH_VARIABLE, folder.join("no-scripts"))
        .env_remove(xur_stub::SKIPPED_PROGRAMS_VARIABLE);
    if let Some(list) = skipped_programs {
        command.env(xur_stub::SKIPPED_PROGRAMS_VARIABLE, list);
    }
    let output = command.output().unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
    assert!(output.status.success());
    String::from_utf8_lossy(&output.stderr).contains("[xur-stub] init")
}

#[test]
fn the_stub_does_nothing_in_a_listed_program() {
    assert!(!starts_in("crashpad_handler", None));
    assert!(starts_in("game", None));
    // A list takes the default one's place, and may be empty.
    assert!(!starts_in("launcher", Some("other, Launcher")));
    assert!(starts_in("crashpad_handler", Some("launcher")));
    assert!(starts_in("crashpad_handler", Some("")));
}

/// A script's thread that nothing joins, in a script that never returns.
#[test]
fn the_error_of_a_thread_nothing_joins_is_logged() {
    let script = std::env::temp_dir().join(format!("thread-error-{}.xur", std::process::id()));
    std::fs::write(
        &script,
        "use std::thread;\n\
         fn stub_main() {\n    \
             thread::spawn(|| [1][5]);\n    \
             loop { thread::sleep(10); }\n\
         }\n",
    )
    .unwrap();
    let mut host = Command::new("sleep")
        .arg("30")
        .env("LD_PRELOAD", stub_library())
        .env(xur_stub::SCRIPT_PATH_VARIABLE, &script)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = Vec::new();
    for line in BufReader::new(host.stderr.take().unwrap()).lines() {
        said.push(line.unwrap());
        if said.last().is_some_and(|line| line.contains("error:")) {
            break;
        }
    }
    host.kill().unwrap();
    host.wait().unwrap();
    std::fs::remove_file(&script).unwrap();
    let last = said.last().map_or("", String::as_str);
    assert!(
        last.starts_with("[xur-stub] error: thread error: "),
        "{said:#?}"
    );
    assert!(
        last.ends_with(&format!("(at {}:3:22)", script.display())),
        "{said:#?}"
    );
}
