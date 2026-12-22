//! The stub's constructor, in a host the library is preloaded into.
#![cfg(all(target_os = "linux", feature = "init"))]

use std::path::PathBuf;
use std::process::Command;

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
