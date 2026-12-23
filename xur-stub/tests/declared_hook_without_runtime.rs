#![cfg(all(feature = "hao-runtime", target_arch = "x86_64"))]

//! A hook made with `std::stub::hooking` that declares a managed object, in
//! a process with no managed runtime attached: nothing could root the object
//! a call passes, so the hook is refused when it is made.

use std::path::Path;
use std::sync::Arc;

use xur_resolve::Program;
use xur_runtime::Value;
use xur_span::MemoryFileLoader;
use xur_vm::Vm;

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

/// What `main` of `source` panics with.
fn panic_of_main(source: &str) -> String {
    let vm = load(source);
    match vm.run_fn("main").expect("no main") {
        Ok(Value::Str(text)) => panic!("{text}"),
        Ok(other) => panic!("{}", other.kind()),
        Err(error) => error.message().to_string(),
    }
}

#[test]
fn a_hook_that_takes_a_managed_object_is_refused_without_a_runtime() {
    // The hook is refused before its target is looked at.
    let why = panic_of_main(
        r#"
use std::stub::coreclr;
use std::stub::hooking;

fn main() -> str {
    match hooking::create_as::<fn(coreclr::ManagedObject, i64) -> i64>(4096, |seen, x| None) {
        Ok(_) => "the hook was made",
        Err(error) => std::panic("{}", error),
    }
}
"#,
    );
    assert!(why.contains("can't be prepared"), "{why}");
    assert!(why.contains("objects"), "{why}");
}

#[test]
fn a_hook_that_returns_a_managed_object_is_refused_without_a_runtime() {
    let why = panic_of_main(
        r#"
use std::stub::coreclr;
use std::stub::hooking;

fn main() -> str {
    match hooking::create_as::<fn(i64) -> coreclr::ManagedObject>(4096, |x| None) {
        Ok(_) => "the hook was made",
        Err(error) => std::panic("{}", error),
    }
}
"#,
    );
    assert!(why.contains("can't be prepared"), "{why}");
}
