//! The thread the stub compiles hot script code on, in a host the library is
//! preloaded into.
#![cfg(all(target_os = "linux", feature = "init", feature = "jit-background"))]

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

/// What the stub said up to the compile of a hot function, and whether it had
/// a thread for compiling then, with `XUR_JIT` as given.
fn compile_in_a_host(name: &str, xur_jit: Option<&str>) -> (Vec<String>, bool) {
    let script = std::env::temp_dir().join(format!("jit-thread-{}-{name}.xur", std::process::id()));
    std::fs::write(
        &script,
        "fn step(i: i64) -> i64 { i + 1 }\n\
         fn stub_main() {\n    \
             let i = 0;\n    \
             while i < 5000 { i = step(i); }\n    \
             std::thread::sleep(500);\n    \
             std::io::eprintln(\"counted to {}\", i);\n    \
             loop { std::thread::sleep(10); }\n\
         }\n",
    )
    .unwrap();
    let mut command = Command::new("sleep");
    command
        .arg("30")
        .env("LD_PRELOAD", stub_library())
        .env(xur_stub::SCRIPT_PATH_VARIABLE, &script)
        .env_remove("XUR_JIT")
        .stderr(Stdio::piped());
    if let Some(setting) = xur_jit {
        command.env("XUR_JIT", setting);
    }
    let mut host = command.spawn().unwrap();
    let mut said = Vec::new();
    for line in BufReader::new(host.stderr.take().unwrap()).lines() {
        said.push(line.unwrap());
        if said.last().is_some_and(|line| line.contains("counted to")) {
            break;
        }
    }
    let has_compile_thread = std::fs::read_dir(format!("/proc/{}/task", host.id()))
        .unwrap()
        .filter_map(|task| std::fs::read_to_string(task.unwrap().path().join("comm")).ok())
        .any(|thread| thread.trim() == "xur-jit");
    host.kill().unwrap();
    host.wait().unwrap();
    std::fs::remove_file(&script).unwrap();
    assert!(
        said.last()
            .is_some_and(|line| line.contains("counted to 5000")),
        "{said:#?}"
    );
    (said, has_compile_thread)
}

fn compiled_step(said: &[String]) -> bool {
    said.iter().any(|line| line.contains("jit: compiled step"))
}

#[test]
fn the_stub_compiles_on_a_thread_of_its_own_by_default() {
    let (said, has_compile_thread) = compile_in_a_host("default", None);
    assert!(compiled_step(&said), "{said:#?}");
    assert!(has_compile_thread, "{said:#?}");
}

#[test]
fn xur_jit_sync_has_the_stub_compile_on_the_calling_thread() {
    let (said, has_compile_thread) = compile_in_a_host("sync", Some("sync"));
    assert!(compiled_step(&said), "{said:#?}");
    assert!(!has_compile_thread, "{said:#?}");
}

#[test]
fn xur_jit_off_has_the_stub_compile_nothing() {
    let (said, has_compile_thread) = compile_in_a_host("off", Some("off"));
    assert!(!compiled_step(&said), "{said:#?}");
    assert!(!has_compile_thread, "{said:#?}");
}
