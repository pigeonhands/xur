//! `il2cpp::loaded()` polled from the moment the stub starts, in a host that
//! loads its game binary, waits, and only then starts the runtime in it, as
//! Unity does. A runtime touched before it has started sets up its collector
//! early, and the game aborts when it then starts the runtime itself; the
//! stand-in binary here aborts at the touch.
//!
//! The host is this test binary run again with the stub preloaded. Passes
//! without running anything where there is no C compiler to build the
//! stand-in with.
#![cfg(all(
    target_os = "linux",
    target_arch = "x86_64",
    feature = "init",
    feature = "il2cpp-unity"
))]

use std::ffi::{CString, c_char, c_int};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// Names, for the host process, the directory it shares with its script.
const DIRECTORY_VARIABLE: &str = "XUR_IL2CPP_START_DIRECTORY";

/// The exports of the runtime a program looks up when it binds it, besides
/// the ones the stand-in implements.
const OTHER_EXPORTS: &[&str] = &[
    "il2cpp_set_data_dir",
    "il2cpp_domain_assembly_open",
    "il2cpp_assembly_get_image",
    "il2cpp_class_from_name",
    "il2cpp_class_get_name",
    "il2cpp_class_get_namespace",
    "il2cpp_class_get_parent",
    "il2cpp_class_is_subclass_of",
    "il2cpp_class_from_type",
    "il2cpp_class_get_element_class",
    "il2cpp_class_value_size",
    "il2cpp_class_get_method_from_name",
    "il2cpp_class_get_field_from_name",
    "il2cpp_class_get_fields",
    "il2cpp_field_get_name",
    "il2cpp_field_get_type",
    "il2cpp_field_get_flags",
    "il2cpp_field_get_offset",
    "il2cpp_field_static_get_value",
    "il2cpp_field_static_set_value",
    "il2cpp_method_get_class",
    "il2cpp_method_get_name",
    "il2cpp_method_get_token",
    "il2cpp_object_get_class",
    "il2cpp_string_new",
    "il2cpp_string_chars",
    "il2cpp_string_length",
    "il2cpp_method_get_param_count",
    "il2cpp_method_get_param",
    "il2cpp_method_get_param_name",
    "il2cpp_method_get_return_type",
    "il2cpp_method_is_instance",
    "il2cpp_type_get_type",
    "il2cpp_type_is_byref",
    "il2cpp_type_get_name",
    "il2cpp_class_get_methods",
    "il2cpp_runtime_invoke",
    "il2cpp_type_get_class_or_element_class",
    "il2cpp_class_is_valuetype",
    "il2cpp_class_is_enum",
    "il2cpp_class_enum_basetype",
    "il2cpp_class_get_type",
    "il2cpp_type_get_object",
    "il2cpp_object_new",
    "il2cpp_gchandle_new",
    "il2cpp_gchandle_get_target",
    "il2cpp_gchandle_free",
    "il2cpp_array_length",
    "il2cpp_array_element_size",
    "il2cpp_array_new",
    "il2cpp_domain_get_assemblies",
    "il2cpp_image_get_class_count",
    "il2cpp_image_get_class",
    "il2cpp_image_get_name",
    "il2cpp_object_unbox",
    "il2cpp_free",
    "il2cpp_shutdown",
];

/// The game binary: every function but the core library's getter aborts the
/// process until `il2cpp_init` has returned, and the core library is there
/// a while before that.
const RUNTIME: &str = r#"
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

static volatile int core_library, returned;
static void started(const char *name) {
    if (!returned) {
        fprintf(stderr, "%s before the runtime started\n", name);
        abort();
    }
}
int il2cpp_init(const char *name) {
    (void)name;
    core_library = 1;
    usleep(300000);
    returned = 1;
    return 1;
}
void *il2cpp_get_corlib(void) { return core_library ? (void *)&core_library : 0; }
void *il2cpp_domain_get(void) { started("il2cpp_domain_get"); return (void *)&core_library; }
void *il2cpp_thread_attach(void *domain) {
    started("il2cpp_thread_attach");
    fprintf(stderr, "a thread was attached\n");
    return domain;
}
void *il2cpp_thread_current(void) { return 0; }
void il2cpp_thread_detach(void *thread) { (void)thread; }
"#;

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

/// Builds the stand-in game binary at `library`; false with no C compiler.
fn build_runtime(library: &Path) -> bool {
    let source = library.with_extension("c");
    let others: String = OTHER_EXPORTS
        .iter()
        .map(|name| format!("void *{name}(void) {{ started(\"{name}\"); return 0; }}\n"))
        .collect();
    std::fs::write(&source, format!("{RUNTIME}{others}")).unwrap();
    match Command::new("cc")
        .args(["-shared", "-fPIC", "-o"])
        .args([library, &source])
        .status()
    {
        Ok(status) => {
            assert!(status.success());
            true
        }
        Err(error) => {
            eprintln!("skipping: no C compiler: {error}");
            false
        }
    }
}

fn wait_for(path: &Path) {
    let started = Instant::now();
    while !path.exists() && started.elapsed() < Duration::from_secs(30) {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(path.exists(), "{} never appeared", path.display());
}

/// The game's side: loads its binary once the script is polling, starts the
/// runtime a while later, and runs until the script is done. A test only in
/// the process the test below starts.
#[test]
fn the_host() {
    let Some(directory) = std::env::var_os(DIRECTORY_VARIABLE).map(PathBuf::from) else {
        return;
    };
    wait_for(&directory.join("polling"));
    let path = CString::new(directory.join("GameAssembly.so").to_str().unwrap()).unwrap();
    // SAFETY: the stand-in binary has no constructors, and exports
    // `int il2cpp_init(const char *)`.
    let init: extern "C" fn(*const c_char) -> c_int = unsafe {
        let library = libc::dlopen(path.as_ptr(), libc::RTLD_NOW);
        assert!(!library.is_null());
        let init = libc::dlsym(library, c"il2cpp_init".as_ptr());
        assert!(!init.is_null());
        std::mem::transmute(init)
    };
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(init(c"game".as_ptr()), 1);
    wait_for(&directory.join("done"));
}

#[test]
fn a_script_that_polls_loaded_from_the_start_leaves_the_runtime_alone_until_it_has_started() {
    let directory = std::env::temp_dir().join(format!("xur-il2cpp-start-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    if !build_runtime(&directory.join("GameAssembly.so")) {
        return;
    }
    let script = directory.join("script.xur");
    std::fs::write(
        &script,
        format!(
            r#"
use std::cell;
use std::fs;
use std::thread;
use std::stub::il2cpp;
use std::stub::il2cpp::bindings;
use std::stub::il2cpp::unity::time;

fn at(name: str) -> str {{ "{directory}/" + name }}

fn stub_main() {{
    let said = [];
    let ran = cell::new("");
    fs::write(at("polling"), "").unwrap();
    loop {{
        match il2cpp::loaded() {{
            Ok(_) => break,
            Err(why) => {{
                if !said.contains(why) {{
                    said.push(why);
                    // Nothing else reaches the runtime before it has started.
                    thread::spawn(|| {{ il2cpp::dispatch(|| {{}}); ran.set("queued"); }});
                    thread::spawn(|| {{ il2cpp::dispatch_call(|| 1); ran.set("called"); }});
                    time::set_scale(2.0);
                    time::frame_count();
                    bindings::Camera::main();
                    bindings::GameObject::find("Player");
                }}
            }}
        }}
        thread::sleep(2);
    }}
    // Attached: the runtime is asked again without complaint.
    il2cpp::loaded().unwrap();
    fs::write(at("said"), said.join("\n") + "\n" + ran.get()).unwrap();
    fs::write(at("done"), "").unwrap();
}}
"#,
            directory = directory.display()
        ),
    )
    .unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["the_host", "--exact", "--nocapture"])
        .env("LD_PRELOAD", stub_library())
        .env(xur_stub::SCRIPT_PATH_VARIABLE, &script)
        .env(DIRECTORY_VARIABLE, &directory)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let said = std::fs::read_to_string(directory.join("said")).unwrap();
    assert!(
        said.contains("the game has not started its IL2CPP runtime yet"),
        "{said}\n{stderr}"
    );
    assert!(said.ends_with('\n'), "a queue took work early: {said}");
    assert_eq!(
        stderr.matches("a thread was attached").count(),
        1,
        "{stderr}"
    );
    std::fs::remove_dir_all(&directory).unwrap();
}
