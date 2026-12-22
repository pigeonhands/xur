//! Scripts for the hook tests: load one, run its `main`.

use std::path::Path;
use std::sync::Arc;

use xur_resolve::Program;
use xur_span::MemoryFileLoader;
use xur_vm::Vm;

/// Loads `src` as `main.xur`, failing on any diagnostic.
pub(crate) fn load(src: &str) -> Vm {
    let registry = crate::make_registry();
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    let messages: Vec<_> = diags.iter().map(|d| d.message.as_str()).collect();
    assert!(diags.is_empty(), "{messages:#?}");
    Vm::new(program, registry, Box::new(std::io::sink()))
}

/// Runs `main`, returning its value; a run error fails the test.
pub(crate) fn run_main(vm: &Vm) -> xur_runtime::Value {
    match vm.run_fn("main").expect("no main") {
        Ok(value) => value,
        Err(e) => panic!("{}", e.message()),
    }
}

/// Runs `main`, which returns text.
pub(crate) fn run_main_text(vm: &Vm) -> String {
    match run_main(vm) {
        xur_runtime::Value::Str(text) => text.to_string(),
        other => panic!("main returned {}, not text", other.kind()),
    }
}

/// Runs `main`, which returns a closure, as a callback a hook can run.
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
pub(crate) fn callback_from_main(vm: &Vm) -> xur_runtime::XurCallback {
    let closure = run_main(vm);
    let handle = vm.shared_handle();
    <xur_runtime::XurCallback as xur_runtime::FromValue>::from_value(&handle, &closure).unwrap()
}
