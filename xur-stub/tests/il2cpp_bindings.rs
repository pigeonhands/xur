//! The typed Unity classes of `std::stub::il2cpp::bindings`: a script that
//! holds one keeps its object alive.
//!
//! The runtime is a stand-in, compiled here and loaded into this process.
//! Passes without running anything where there is no C compiler.
#![cfg(all(target_os = "linux", target_arch = "x86_64", feature = "il2cpp-unity"))]

use std::ffi::CString;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use xur_resolve::Program;
use xur_runtime::Value;
use xur_span::MemoryFileLoader;
use xur_vm::Vm;

/// The exports of the runtime a program looks up when it binds it, besides
/// the ones the stand-in implements.
const OTHER_EXPORTS: &[&str] = &[
    "il2cpp_init",
    "il2cpp_set_data_dir",
    "il2cpp_thread_attach",
    "il2cpp_thread_detach",
    "il2cpp_class_get_name",
    "il2cpp_class_get_namespace",
    "il2cpp_class_is_valuetype",
    "il2cpp_class_is_enum",
    "il2cpp_class_get_parent",
    "il2cpp_class_is_subclass_of",
    "il2cpp_class_from_type",
    "il2cpp_class_get_element_class",
    "il2cpp_class_value_size",
    "il2cpp_class_get_field_from_name",
    "il2cpp_class_get_fields",
    "il2cpp_class_get_method_from_name",
    "il2cpp_field_get_name",
    "il2cpp_field_get_type",
    "il2cpp_field_get_flags",
    "il2cpp_field_get_offset",
    "il2cpp_field_static_get_value",
    "il2cpp_field_static_set_value",
    "il2cpp_method_get_class",
    "il2cpp_method_get_name",
    "il2cpp_method_get_token",
    "il2cpp_method_get_param_count",
    "il2cpp_method_get_param",
    "il2cpp_method_get_param_name",
    "il2cpp_method_get_return_type",
    "il2cpp_method_is_instance",
    "il2cpp_type_get_type",
    "il2cpp_type_is_byref",
    "il2cpp_type_get_name",
    "il2cpp_type_get_class_or_element_class",
    "il2cpp_object_get_class",
    "il2cpp_string_new",
    "il2cpp_string_chars",
    "il2cpp_string_length",
    "il2cpp_class_get_methods",
    "il2cpp_runtime_invoke",
    "il2cpp_class_enum_basetype",
    "il2cpp_class_get_type",
    "il2cpp_type_get_object",
    "il2cpp_gchandle_get_target",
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

/// Every class makes one object, and `handles` counts the handles that keep
/// it alive.
const RUNTIME: &str = r#"
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

static int something, object;
int handles;

void *il2cpp_get_corlib(void) { return &something; }
void *il2cpp_domain_get(void) { return &something; }
void *il2cpp_thread_current(void) { return &something; }
void *il2cpp_domain_assembly_open(void *domain, const char *name) { return &something; }
void *il2cpp_assembly_get_image(void *assembly) { return &something; }
void *il2cpp_class_from_name(void *image, const char *space, const char *name) { return &something; }
void *il2cpp_object_new(void *class) { return &object; }
void *il2cpp_gchandle_new(void *kept, _Bool pinned) {
    if (kept != &object) abort();
    handles++;
    return &handles;
}
void il2cpp_gchandle_free(void *handle) { handles--; }
"#;

/// Compiles the stand-in runtime and loads it; `None` with no C compiler.
/// Gives where it counts the handles.
fn load_runtime() -> Option<*const i32> {
    // The stub looks for the file as long as this process runs, so it is
    // left there, for the next run to write again.
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("il2cpp_bindings");
    std::fs::create_dir_all(&folder).unwrap();
    let library = folder.join("GameAssembly.so");
    let source = library.with_extension("c");
    let others: String = OTHER_EXPORTS
        .iter()
        .map(|name| format!("void {name}(void) {{ fprintf(stderr, \"{name}\\n\"); abort(); }}\n"))
        .collect();
    std::fs::write(&source, format!("{RUNTIME}{others}")).unwrap();
    let compiled = Command::new("cc")
        .args(["-shared", "-fPIC", "-O1", "-o"])
        .args([&library, &source])
        .status();
    match compiled {
        Ok(status) => assert!(status.success()),
        Err(error) => {
            eprintln!("skipping: no C compiler: {error}");
            return None;
        }
    }
    let path = CString::new(library.to_str().unwrap()).unwrap();
    // SAFETY: the library runs nothing when it is loaded, and is not
    // unloaded.
    let handles = unsafe {
        let library = libc::dlopen(path.as_ptr(), libc::RTLD_NOW);
        assert!(!library.is_null());
        libc::dlsym(library, c"handles".as_ptr())
    };
    assert!(!handles.is_null());
    Some(handles.cast())
}

/// What `main` of a script gives.
fn run(main: &str) -> Value {
    let source = format!("use std::stub::il2cpp;\nuse std::stub::il2cpp::bindings;\n{main}");
    let registry = xur_std::registry();
    xur_stub::register_modules(&registry);
    let registry = Arc::new(registry);
    let (program, diagnostics) = Program::load(
        Path::new("main.xur"),
        Box::new(MemoryFileLoader::new([("main.xur", source.as_str())])),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    let messages: Vec<_> = diagnostics.iter().map(|d| d.message.as_str()).collect();
    assert!(diagnostics.is_empty(), "{messages:#?}");
    let vm = Vm::new(program, registry, Box::new(std::io::sink()));
    vm.run_main().unwrap_or_else(|error| panic!("{error}"))
}

#[test]
fn a_typed_value_keeps_its_object_alive() {
    let Some(handles) = load_runtime() else {
        return;
    };
    // SAFETY: the runtime stays loaded, and only this thread uses it.
    let handles = || unsafe { handles.read_volatile() };
    let transform = run(r#"
fn main() -> _ {
    let class = il2cpp::loaded().unwrap().class("Game", "", "Unit").unwrap();
    bindings::Transform::of(class.new_object())
}
"#);
    assert!(handles() > 0, "the object is only the script's to keep");
    drop(transform);
    assert_eq!(handles(), 0);

    // The object it gives back is kept alive too, and is the same one.
    let object = run(r#"
fn main() -> _ {
    let class = il2cpp::loaded().unwrap().class("Game", "", "Unit").unwrap();
    let made = class.new_object();
    let given = bindings::Transform::of(made).object();
    if given.address() != made.address() { return il2cpp::null(); }
    given
}
"#);
    assert!(handles() > 0);
    drop(object);
    assert_eq!(handles(), 0);
}
