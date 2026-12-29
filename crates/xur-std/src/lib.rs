//! Xur's standard library, `std`.
//!
//! It is registered like any other native module, so embedders can run
//! programs with a different standard library, or register more modules
//! alongside it. Each submodule registers itself.
//!
//! [`registry`] is a registry with `std` in it, and [`register`] adds `std` to
//! one of the host's. [`PRELUDE`] is the part written in Xur (`Option`,
//! `Result` and their methods), which a program is loaded with. Modules that
//! need the operating system or a large dependency are behind cargo features;
//! [`module_feature`] says which one a module needs.
//!
//! # Running a program with `std`
//!
//! ```
//! use std::path::Path;
//! use std::sync::Arc;
//!
//! use xur_resolve::Program;
//! use xur_runtime::Value;
//! use xur_span::MemoryFileLoader;
//! use xur_vm::{Vm, VmOptions};
//!
//! let source = r#"
//!     use std::math;
//!     fn main() -> f64 { math::sqrt(geo::area(3.0, 12.0)) }"#;
//!
//! // `std`, and a module of the host's own beside it.
//! let registry = xur_std::registry();
//! registry
//!     .module("geo")
//!     .function("area", |width: f64, height: f64| width * height);
//! let registry = Arc::new(registry);
//!
//! let (program, diagnostics) = Program::load(
//!     Path::new("main.xur"),
//!     Box::new(MemoryFileLoader::new([("main.xur", source)])),
//!     Box::new(Arc::clone(&registry)),
//!     Some(xur_std::PRELUDE),
//! )
//! .unwrap();
//! assert!(diagnostics.is_empty());
//! let vm = Vm::with_options(program, registry, VmOptions::default()).unwrap();
//! assert_eq!(vm.run_main().unwrap(), Value::float(6.0));
//! ```

mod any;
mod assert;
mod bytes;
mod cell;
#[cfg(feature = "cli")]
mod cli;
#[cfg(feature = "datetime")]
mod datetime;
#[cfg(feature = "rust_decimal")]
pub mod decimal;
mod describe;
#[cfg(any(feature = "re-asm", feature = "re-image", feature = "re-dotnet"))]
mod enum_arg;
#[cfg(feature = "env")]
mod env;
mod features;
pub mod fmt;
#[cfg(feature = "fs")]
mod fs;
#[cfg(feature = "egui-widgets")]
pub mod gui;
#[cfg(feature = "hash")]
mod hash;
#[cfg(feature = "http-api")]
pub mod http;
pub mod io;
pub mod jit;
#[cfg(feature = "json")]
pub mod json;
mod list;
#[cfg(feature = "log")]
mod log;
mod map;
mod math;
mod mem;
#[cfg(feature = "native")]
pub mod native;
mod native_enum_test;
#[cfg(feature = "net")]
mod net;
mod num;
mod path;
#[cfg(feature = "process")]
mod process;
#[cfg(feature = "ptr")]
mod ptr;
#[cfg(feature = "random")]
mod random;
pub mod re;
mod record;
pub mod reflect;
#[cfg(feature = "regex")]
mod regex;
mod sort;
mod str;
#[cfg(feature = "stub-config")]
pub mod stub_config;
pub mod stub_install;
mod sync;
#[cfg(feature = "thread")]
mod thread;
#[cfg(feature = "time")]
mod time;
mod xur;

pub use features::module_feature;
pub use xur::{set_argv, set_invoked_by};

/// Compiles the examples of the README as tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeExamples;

include!(concat!(env!("OUT_DIR"), "/prelude.rs"));

use xur_runtime::registry::{ElemHint, RawSig, XurType};
use xur_runtime::{Context, Registry, RunResult, RuntimeError, TypeDesc, Value};

/// A registry holding only `std`.
pub fn registry() -> Registry {
    let registry = Registry::new();
    register(&registry);
    registry
}

/// Registers `std` and its submodules in `registry`.
pub fn register(registry: &Registry) {
    registry
        .module("std")
        .raw_function_sig(
            "import",
            RawSig::new()
                .param("path", TypeDesc::STR)
                .returns(TypeDesc::MODULE)
                .lsp(XurType::Module),
            import,
        )
        .raw_function_sig(
            "try_import",
            RawSig::new()
                .param("path", TypeDesc::STR)
                .returns(TypeDesc::result(TypeDesc::MODULE, TypeDesc::STR))
                .lsp(XurType::Named(
                    "Result",
                    &[ElemHint::Name("module"), ElemHint::Name("str")],
                )),
            try_import,
        )
        .raw_function_sig(
            "panic",
            RawSig::new()
                .param("format", TypeDesc::STR)
                .rest("args", TypeDesc::ANY)
                .returns(TypeDesc::NEVER),
            panic,
        )
        .raw_function_sig(
            "argv",
            RawSig::new()
                .returns(TypeDesc::list(TypeDesc::STR))
                .lsp(XurType::list::<String>()),
            argv,
        )
        // Built-in attributes (parsed by the registry attribute system).
        .register_attribute::<xur_runtime::JitLevel>("jit", xur_resolve::AttributeKind::Fn)
        // Inner (module) attributes on the entrypoint file, controlling the JIT
        // for the whole program. Read by the VM; see `Shared`.
        .register_attribute::<xur_runtime::DisableJit>(
            "disable_jit",
            xur_resolve::AttributeKind::Module,
        )
        .register_attribute::<xur_runtime::DisableAutoJit>(
            "disable_auto_jit",
            xur_resolve::AttributeKind::Module,
        )
        // Read where variables are assigned, by the checker and by lowering.
        .register_attribute::<xur_runtime::DynamicTyping>(
            xur_resolve::DYNAMIC_TYPING,
            xur_resolve::AttributeKind::Module,
        );
    registry.module("std::fmt").raw_function_sig(
        "format",
        RawSig::new()
            .param("template", TypeDesc::STR)
            .rest("args", TypeDesc::ANY)
            .returns(TypeDesc::of::<String>()),
        format,
    );
    io::register(registry);
    #[cfg(feature = "fs")]
    fs::register(registry);
    #[cfg(feature = "process")]
    process::register(registry);
    #[cfg(feature = "thread")]
    thread::register(registry);
    sync::register(registry);
    #[cfg(feature = "net")]
    net::register(registry);
    any::register(registry);
    assert::register(registry);
    reflect::register(registry);
    jit::register(registry);
    #[cfg(feature = "egui-widgets")]
    gui::register(registry);
    #[cfg(feature = "http-api")]
    http::register(registry);
    #[cfg(feature = "json")]
    json::register(registry);
    re::register(registry);
    math::register(registry);
    mem::register(registry);
    #[cfg(feature = "native")]
    native::register(registry);
    native_enum_test::register(registry);
    list::register(registry);
    #[cfg(feature = "log")]
    log::register(registry);
    map::register(registry);
    bytes::register(registry);
    cell::register(registry);
    str::register(registry);
    num::register(registry);
    path::register(registry);
    #[cfg(feature = "ptr")]
    ptr::register(registry);
    record::register(registry);
    #[cfg(feature = "regex")]
    regex::register(registry);
    #[cfg(feature = "datetime")]
    datetime::register(registry);
    #[cfg(feature = "time")]
    time::register(registry);
    #[cfg(feature = "env")]
    env::register(registry);
    #[cfg(feature = "random")]
    random::register(registry);
    #[cfg(feature = "hash")]
    hash::register(registry);
    xur::register(registry);
    #[cfg(feature = "cli")]
    cli::register(registry);
    #[cfg(feature = "rust_decimal")]
    decimal::register(registry);
}

/// `std::import(path)`: loads a module, which may be computed at runtime.
fn import(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    match args {
        [Value::Str(path)] => cx.import(path),
        _ => Err(RuntimeError::new(
            "`std::import` takes a single path string",
        )),
    }
}

/// `std::try_import(path)`: like `import`, but returns `Result<module, str>`
/// instead of stopping the program.
fn try_import(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    match args {
        [Value::Str(path)] => {
            let lang = *cx.lang();
            match cx.import(path) {
                Ok(module) => Ok(Value::adt(lang.ok, vec![module])),
                Err(error) => Ok(Value::adt(lang.err, vec![Value::str(error.message())])),
            }
        }
        _ => Err(RuntimeError::new(
            "`std::try_import` takes a single path string",
        )),
    }
}

/// `Some(value)` or `None`, as Xur values.
fn option(cx: &dyn Context, value: Option<Value>) -> Value {
    let lang = cx.lang();
    match value {
        Some(value) => Value::adt(lang.some, vec![value]),
        None => Value::adt(lang.none, Vec::new()),
    }
}

/// `Ok(value)` or `Err(message)`, as Xur values.
fn result(cx: &dyn Context, value: Result<Value, String>) -> Value {
    let lang = cx.lang();
    match value {
        Ok(value) => Value::adt(lang.ok, vec![value]),
        Err(message) => Value::adt(lang.err, vec![Value::str(&message)]),
    }
}

/// How Rust errors appear in Xur: as the `Err` of a `Result`, by message.
fn error_text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

/// `std::fmt::format(template, args...)`: returns a formatted string.
fn format(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    let Some((Value::Str(template), args)) = args.split_first() else {
        return Err(RuntimeError::new("`format` takes a format string"));
    };
    Ok(Value::str(&fmt::format(cx, template, args)?))
}

/// `std::argv()`: the program's argument list as set by `set_argv`.
fn argv(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    if !args.is_empty() {
        return Err(RuntimeError::new("`std::argv` takes no arguments"));
    }
    let Some((script, rest)) = xur::ARGV.get() else {
        return Ok(Value::list(Vec::new()));
    };
    let mut items: Vec<Value> = Vec::with_capacity(1 + rest.len());
    items.push(option(cx, script.clone()));
    items.extend(rest.iter().map(|a| Value::str(a)));
    Ok(Value::list(items))
}

/// `std::panic(format, args...)`: stops the program with a runtime error,
/// formatted like `println`.
fn panic(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    let Some((Value::Str(template), args)) = args.split_first() else {
        return Err(RuntimeError::new("`panic` takes a format string"));
    };
    Err(RuntimeError::new(fmt::format(cx, template, args)?))
}
