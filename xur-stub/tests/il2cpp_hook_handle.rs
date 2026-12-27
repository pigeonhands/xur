//! The `Hook` a script gets for hooking an IL2CPP method: it takes the hook
//! off and puts it back, and dropped, leaves it on.
//!
//! The runtime is a stand-in, compiled here and loaded into this process.
//! Passes without running anything where there is no C compiler.
#![cfg(all(
    target_os = "linux",
    target_arch = "x86_64",
    feature = "il2cpp-runtime"
))]

use std::ffi::CString;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, OnceLock};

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
    "il2cpp_class_get_parent",
    "il2cpp_class_is_subclass_of",
    "il2cpp_class_from_type",
    "il2cpp_class_get_element_class",
    "il2cpp_class_value_size",
    "il2cpp_class_get_field_from_name",
    "il2cpp_class_get_fields",
    "il2cpp_field_get_name",
    "il2cpp_field_get_type",
    "il2cpp_field_get_flags",
    "il2cpp_field_get_offset",
    "il2cpp_field_static_get_value",
    "il2cpp_field_static_set_value",
    "il2cpp_method_get_token",
    "il2cpp_object_get_class",
    "il2cpp_string_new",
    "il2cpp_string_chars",
    "il2cpp_string_length",
    "il2cpp_class_get_methods",
    "il2cpp_runtime_invoke",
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
    "il2cpp_shutdown",
];

/// One class, `Scales`, with static methods that take an `int` and return
/// twice it, one method for each test.
const RUNTIME: &str = r#"
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct { void *code; const char *name; } Method;
static int int_type;

#define METHOD(name) \
    __attribute__((noinline)) int name(int value, void *method) { \
        volatile int doubled = value * 2; return doubled; }
METHOD(Handled) METHOD(Dropped) METHOD(Stacked) METHOD(Guarded)
static Method methods[] = {
    { Handled, "Handled" }, { Dropped, "Dropped" }, { Stacked, "Stacked" }, { Guarded, "Guarded" },
};

void *il2cpp_get_corlib(void) { return &int_type; }
void *il2cpp_domain_get(void) { return &int_type; }
void *il2cpp_thread_current(void) { return &int_type; }
void *il2cpp_domain_assembly_open(void *domain, const char *name) { return &int_type; }
void *il2cpp_assembly_get_image(void *assembly) { return &int_type; }
void *il2cpp_class_from_name(void *image, const char *space, const char *name) { return &int_type; }
const char *il2cpp_class_get_name(void *class) { return "Scales"; }
const char *il2cpp_class_get_namespace(void *class) { return ""; }
_Bool il2cpp_class_is_valuetype(void *class) { return 0; }
_Bool il2cpp_class_is_enum(void *class) { return 0; }
void *il2cpp_class_get_method_from_name(void *class, const char *name, int count) {
    for (size_t i = 0; i < sizeof methods / sizeof *methods; i++)
        if (!strcmp(methods[i].name, name)) return &methods[i];
    return 0;
}
void *il2cpp_method_get_class(Method *method) { return &int_type; }
const char *il2cpp_method_get_name(Method *method) { return method->name; }
uint32_t il2cpp_method_get_param_count(Method *method) { return 1; }
void *il2cpp_method_get_param(Method *method, uint32_t index) { return &int_type; }
const char *il2cpp_method_get_param_name(Method *method, uint32_t index) { return "value"; }
void *il2cpp_method_get_return_type(Method *method) { return &int_type; }
_Bool il2cpp_method_is_instance(Method *method) { return 0; }
int il2cpp_type_get_type(void *type) { return 0x08; }
_Bool il2cpp_type_is_byref(void *type) { return 0; }
char *il2cpp_type_get_name(void *type) { return strdup("System.Int32"); }
void *il2cpp_type_get_class_or_element_class(void *type) { return type; }
void il2cpp_free(void *memory) { free(memory); }
"#;

/// The stand-in runtime, compiled and loaded once; `None` with no C
/// compiler.
fn runtime() -> Option<usize> {
    static LOADED: OnceLock<Option<usize>> = OnceLock::new();
    *LOADED.get_or_init(|| {
        // The stub looks for the file as long as this process runs, so it is
        // left there, for the next run to write again.
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("il2cpp_hook_handle");
        std::fs::create_dir_all(&folder).unwrap();
        let library = folder.join("GameAssembly.so");
        let source = library.with_extension("c");
        let others: String = OTHER_EXPORTS
            .iter()
            .map(|name| {
                format!("void {name}(void) {{ fprintf(stderr, \"{name}\\n\"); abort(); }}\n")
            })
            .collect();
        std::fs::write(&source, format!("{RUNTIME}{others}")).unwrap();
        let compiled = Command::new("cc")
            .args(["-shared", "-fPIC", "-O1", "-o"])
            .args([&library, &source])
            .status();
        match compiled {
            Ok(status) => {
                assert!(status.success());
                let path = CString::new(library.to_str().unwrap()).unwrap();
                // SAFETY: the library runs nothing when it is loaded.
                let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW) };
                assert!(!handle.is_null());
                Some(handle as usize)
            }
            Err(error) => {
                eprintln!("skipping: no C compiler: {error}");
                None
            }
        }
    })
}

/// Calls the compiled code of the method `name`, as the game does.
fn call(name: &str, value: i32) -> i32 {
    let name = CString::new(name).unwrap();
    // SAFETY: the runtime is loaded, and exports each method's code as an
    // `int(int, MethodInfo *)`.
    unsafe {
        let code = libc::dlsym(runtime().unwrap() as *mut libc::c_void, name.as_ptr());
        assert!(!code.is_null());
        let code: extern "C" fn(i32, *const u8) -> i32 = std::mem::transmute(code);
        code(value, std::ptr::null())
    }
}

/// A script whose `main` gives closures to run, by position.
struct Script {
    vm: Vm,
    steps: Value,
}

impl Script {
    /// Compiles and starts `main`, with `method(name)` to find a method of
    /// `Scales` by. The script names no module but `il2cpp`.
    fn start(main: &str) -> Self {
        let source = format!(
            "use std::stub::il2cpp;\n\
             fn method(name: str) -> il2cpp::Method {{\n    \
                 il2cpp::loaded().unwrap().class(\"Game\", \"\", \"Scales\").unwrap()\
                 .method(name, 1).unwrap()\n\
             }}\n{main}"
        );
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
        let steps = vm.run_main().unwrap_or_else(|error| panic!("{error}"));
        Self { vm, steps }
    }

    /// Runs closure `index`.
    fn step(&self, index: usize) -> Value {
        let Value::Tuple(steps) = &self.steps else {
            panic!("main gives a tuple");
        };
        self.vm
            .call_value(&steps[index], &[])
            .unwrap_or_else(|error| panic!("{error}"))
    }
}

#[test]
fn a_hook_is_taken_off_and_put_back_by_its_handle() {
    if runtime().is_none() {
        return;
    }
    assert_eq!(call("Handled", 3), 6);
    let script = Script::start(
        r#"
fn main() -> _ {
    let hook = method("Handled").hook(|ctx| Some(ctx.arg("value") + 100));
    (
        || hook.is_applied().unwrap(),
        || hook.remove().unwrap(),
        || hook.apply().unwrap(),
        || hook.target().unwrap() == method("Handled").code_address(),
    )
}
"#,
    );
    let [is_applied, remove, apply, is_on_the_method] = [0, 1, 2, 3];
    // It was applied as it was made.
    assert_eq!(script.step(is_applied), Value::Bool(true));
    assert_eq!(script.step(is_on_the_method), Value::Bool(true));
    assert_eq!(call("Handled", 3), 103);
    script.step(remove);
    assert_eq!(script.step(is_applied), Value::Bool(false));
    assert_eq!(call("Handled", 3), 6);
    script.step(apply);
    assert_eq!(call("Handled", 3), 103);
    script.step(remove);
    assert_eq!(call("Handled", 3), 6);
}

#[test]
fn a_hook_whose_handle_is_dropped_stays_on() {
    if runtime().is_none() {
        return;
    }
    let script = Script::start(
        r#"
fn main() {
    method("Dropped").hook(|ctx| Some(ctx.arg(0) + 100));
}
"#,
    );
    assert_eq!(call("Dropped", 3), 103);
    drop(script);
    assert_eq!(call("Dropped", 3), 103);
}

#[test]
fn hooks_stack_and_come_off_in_the_opposite_order() {
    if runtime().is_none() {
        return;
    }
    let script = Script::start(
        r#"
fn main() -> _ {
    let first = method("Stacked").hook(|ctx| Some(ctx.call() + 100));
    let second = method("Stacked").hook(|ctx| Some(ctx.call() * 10));
    (
        || first.remove().is_err(),
        || second.remove().unwrap(),
        || first.remove().unwrap(),
    )
}
"#,
    );
    let [remove_covered, remove_second, remove_first] = [0, 1, 2];
    assert_eq!(call("Stacked", 3), 1060);
    // The one beneath can't come off, and nothing changes.
    assert_eq!(script.step(remove_covered), Value::Bool(true));
    assert_eq!(call("Stacked", 3), 1060);
    script.step(remove_second);
    assert_eq!(call("Stacked", 3), 106);
    script.step(remove_first);
    assert_eq!(call("Stacked", 3), 6);
}

#[test]
fn a_guard_takes_the_hook_off_when_it_goes() {
    if runtime().is_none() {
        return;
    }
    let script = Script::start(
        r#"
fn main() -> _ {
    let hook = method("Guarded").hook(|ctx| Some(-1));
    (|| hook.guard().unwrap(), || hook.is_applied().unwrap())
}
"#,
    );
    let [guard, is_applied] = [0, 1];
    let guard = script.step(guard);
    assert_eq!(call("Guarded", 3), -1);
    drop(guard);
    assert_eq!(script.step(is_applied), Value::Bool(false));
    assert_eq!(call("Guarded", 3), 6);
}
