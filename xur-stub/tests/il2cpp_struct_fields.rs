//! Fields whose type is a struct, read and written by a script. A script
//! gets at the first 32 bits of one, or at all of it when it is smaller. The
//! runtime reads and writes a static struct whole, whatever a script asks
//! for of it.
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
    "il2cpp_set_data_dir",
    "il2cpp_class_get_name",
    "il2cpp_class_get_namespace",
    "il2cpp_class_get_parent",
    "il2cpp_class_is_subclass_of",
    "il2cpp_class_get_element_class",
    "il2cpp_class_get_method_from_name",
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
    "il2cpp_type_get_name",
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
    "il2cpp_init",
    "il2cpp_thread_attach",
    "il2cpp_thread_detach",
];

/// One class, `Holder`, with a field of each struct type in an object and
/// one with the class, named by the struct's size. Around each is storage of
/// its neighbours, all of it `0x11` bytes; the field's own bytes count up
/// from 1. `Clean*` says whether nothing but the field's first `count` bytes
/// has changed, and is asked for as an integer field.
const RUNTIME: &str = r#"
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

enum { HEADER = 16, SLOT = 256, BEFORE = 64, SIZES = 5 };
enum { INT32 = 0x08, VALUETYPE = 0x11, STATIC = 0x10 };

typedef struct { int element, size; } Type;
typedef struct { char name[32]; Type type; int is_static, index; } Field;

static const int sizes[SIZES] = { 1, 2, 3, 4, 200 };
static Field fields[4 * SIZES];
static unsigned char statics[SIZES * SLOT];
static unsigned char object[HEADER + SIZES * SLOT];

static void fill(unsigned char *slots) {
    memset(slots, 0x11, SIZES * SLOT);
    for (int i = 0; i < SIZES; i++)
        for (int byte = 0; byte < sizes[i]; byte++)
            slots[i * SLOT + BEFORE + byte] = byte + 1;
}
__attribute__((constructor)) static void set_up(void) {
    fill(statics);
    fill(object + HEADER);
    for (int i = 0; i < SIZES; i++)
        for (int is_static = 0; is_static < 2; is_static++) {
            Field *field = &fields[2 * i + is_static];
            snprintf(field->name, sizeof field->name, "%s%d", is_static ? "Static" : "Instance", sizes[i]);
            field->type = (Type){ VALUETYPE, sizes[i] };
            field->is_static = is_static;
            field->index = i;
            Field *clean = &fields[2 * SIZES + 2 * i + is_static];
            *clean = *field;
            snprintf(clean->name, sizeof clean->name, "Clean%s", field->name);
            clean->type = (Type){ INT32, 0 };
            clean->is_static = 1;
        }
}
static int is_clean(Field *field) {
    int index = (field - fields - 2 * SIZES) / 2, is_static = (field - fields) % 2;
    unsigned char *slot = (is_static ? statics : object + HEADER) + index * SLOT, expected[SIZES * SLOT];
    fill(expected);
    int first = sizes[index] < 4 ? sizes[index] : 4;
    memcpy(expected + index * SLOT + BEFORE, slot + BEFORE, first);
    return !memcmp(slot, expected + index * SLOT, SLOT);
}

void *il2cpp_get_corlib(void) { return object; }
void *il2cpp_domain_get(void) { return object; }
void *il2cpp_thread_current(void) { return object; }
void *il2cpp_domain_assembly_open(void *domain, const char *name) { return object; }
void *il2cpp_assembly_get_image(void *assembly) { return object; }
void *il2cpp_class_from_name(void *image, const char *space, const char *name) { return object; }
void *il2cpp_object_new(void *class) { return object; }
void *il2cpp_gchandle_new(void *target, _Bool pinned) { return target; }
void il2cpp_gchandle_free(void *handle) {}
void *il2cpp_class_get_field_from_name(void *class, const char *name) {
    for (int i = 0; i < 4 * SIZES; i++)
        if (!strcmp(fields[i].name, name)) return &fields[i];
    return 0;
}
const char *il2cpp_field_get_name(Field *field) { return field->name; }
void *il2cpp_field_get_type(Field *field) { return &field->type; }
int il2cpp_field_get_flags(Field *field) { return field->is_static ? STATIC : 0; }
size_t il2cpp_field_get_offset(Field *field) { return HEADER + field->index * SLOT + BEFORE; }
_Bool il2cpp_type_is_byref(Type *type) { return 0; }
int il2cpp_type_get_type(Type *type) { return type->element; }
void *il2cpp_class_from_type(Type *type) { return type; }
void *il2cpp_class_get_fields(Type *class, void **iterator) { return 0; }
void *il2cpp_type_get_class_or_element_class(Type *type) { return type; }
_Bool il2cpp_class_is_valuetype(Type *class) { return 1; }
_Bool il2cpp_class_is_enum(Type *class) { return 0; }
int il2cpp_class_value_size(Type *class, uint32_t *alignment) {
    if (alignment) *alignment = 1;
    return class->size;
}
void il2cpp_field_static_get_value(Field *field, void *value) {
    if (field->type.element == INT32) { *(int *)value = is_clean(field); return; }
    memcpy(value, statics + field->index * SLOT + BEFORE, field->type.size);
}
void il2cpp_field_static_set_value(Field *field, void *value) {
    memcpy(statics + field->index * SLOT + BEFORE, value, field->type.size);
}
"#;

/// Compiles the stand-in runtime and loads it, once; false with no C
/// compiler.
fn has_runtime() -> bool {
    static LOADED: OnceLock<bool> = OnceLock::new();
    *LOADED.get_or_init(|| {
        // The stub looks for the file as long as this process runs, so it is
        // left there, for the next run to write again.
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("il2cpp_struct_fields");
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
            .args(["-shared", "-fPIC", "-o"])
            .args([&library, &source])
            .status();
        match compiled {
            Ok(status) => {
                assert!(status.success());
                let path = CString::new(library.to_str().unwrap()).unwrap();
                // SAFETY: the library's constructor only fills its own data.
                let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW) };
                assert!(!handle.is_null());
                true
            }
            Err(error) => {
                eprintln!("skipping: no C compiler: {error}");
                false
            }
        }
    })
}

/// Compiles `source` against the standard library and the stub's modules.
fn load(source: &str) -> Vm {
    let registry = Arc::new({
        let registry = xur_std::registry();
        xur_stub::register_modules(&registry);
        registry
    });
    let loader = MemoryFileLoader::new([("main.xur", source)]);
    let (program, diagnostics) = Program::load(
        Path::new("main.xur"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    let messages: Vec<_> = diagnostics.iter().map(|d| d.message.as_str()).collect();
    assert!(diagnostics.is_empty(), "{messages:#?}");
    Vm::new(program, registry, Box::new(std::io::sink()))
}

/// Reads the struct field `name` (of the object, or of the class), writes
/// `written` to it and reads it again. Gives what it read both times.
/// Nothing but the field's first bytes may have changed.
fn read_write_read(name: &str, written: i64) -> (i64, i64) {
    let (read, write) = if name.starts_with("Static") {
        ("read_static()", "write_static(")
    } else {
        ("read(object)", "write(object, ")
    };
    let vm = load(&format!(
        r#"
use std::stub::il2cpp;

fn main() -> (i64, i64, i64) {{
    let class = il2cpp::loaded().unwrap().class("Game", "", "Holder").unwrap();
    let object = class.new_object();
    let field = class.field("{name}").unwrap();
    let before = field.{read};
    field.{write}{written});
    (before, field.{read}, class.field("Clean{name}").unwrap().read_static())
}}
"#
    ));
    let results = match vm.run_fn("main").expect("no main") {
        Ok(Value::Tuple(results)) => results,
        Ok(other) => panic!("{}", other.kind()),
        Err(error) => panic!("{}", error.message()),
    };
    let integer = |index: usize| match &results[index] {
        Value::Int(number) => number.to_i64().unwrap(),
        other => panic!("{}", other.kind()),
    };
    assert_eq!(integer(2), 1, "{name}: bytes past the ones written changed");
    (integer(0), integer(1))
}

#[test]
fn a_struct_smaller_than_32_bits_is_read_and_written_at_its_own_size() {
    if !has_runtime() {
        return;
    }
    for place in ["Instance", "Static"] {
        let field = |size: usize| format!("{place}{size}");
        assert_eq!(read_write_read(&field(1), 0x7fff_ff85), (0x01, 0x85));
        assert_eq!(read_write_read(&field(2), 0x7fff_8586), (0x0201, 0x8586));
        assert_eq!(
            read_write_read(&field(3), 0x7f85_8687),
            (0x03_0201, 0x85_8687)
        );
    }
}

#[test]
fn a_struct_is_read_and_written_as_its_first_32_bits() {
    if !has_runtime() {
        return;
    }
    for name in ["Instance4", "Static4", "Instance200"] {
        assert_eq!(read_write_read(name, -7), (0x0403_0201, -7), "{name}");
    }
}

#[test]
fn a_static_struct_larger_than_32_bits_keeps_the_rest_of_it() {
    if !has_runtime() {
        return;
    }
    assert_eq!(read_write_read("Static200", -7), (0x0403_0201, -7));
}
