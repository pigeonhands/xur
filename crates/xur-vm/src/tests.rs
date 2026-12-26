use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

use xur_resolve::Program;
use xur_span::{MemoryFileLoader, RealFileLoader};

use crate::Vm;

mod arithmetic;
mod assign_ops;
mod attribute_paths;
mod attribute_sites;
mod attributes;
mod bindings;
mod builtin_attributes;
mod builtin_type_names;
mod callbacks;
mod compiled_calls;
mod cycles;
mod dispatch_and_frames;
mod error_kinds;
mod foreign_pointers;
mod imports;
mod int_literals;
mod jit_heap_values;
mod jit_match_and_data;
mod jit_numeric_and_calls;
mod keep_type;
mod language;
mod native_types;
mod operand_order;
mod poisoned_locks;
mod range_loops;
mod repr_casts;
mod reverse_engineering;
mod standard_library;
mod string_concat;
mod tracing_and_processes;
mod try_operator;
mod tuple_ctors;
mod typed_lets;
mod typed_lists;
mod typed_pointers;
mod types_and_layout;
mod unjoined_threads;
mod use_files;
mod vm_options;

/// Captures what a program prints.
#[derive(Clone, Default)]
struct Output(Arc<Mutex<Vec<u8>>>);

impl Write for Output {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Runs the program made of `files` (the first is the root), returning
/// what it printed, or the runtime error.
fn run_files(files: &[(&str, &str)]) -> Result<String, String> {
    run_files_with(xur_std::registry(), files)
}

/// `run_files` over `registry`, for tests that register their own natives.
fn run_files_with(
    registry: xur_runtime::Registry,
    files: &[(&str, &str)],
) -> Result<String, String> {
    run_files_over(registry, Some(xur_std::PRELUDE), files)
}

/// `run_files_with` and the given prelude, for a registry without `std`.
fn run_files_over(
    registry: xur_runtime::Registry,
    prelude: Option<&'static str>,
    files: &[(&str, &str)],
) -> Result<String, String> {
    let registry = Arc::new(registry);
    let loader = MemoryFileLoader::new(files.iter().copied());
    let (program, diags) = Program::load(
        Path::new(files[0].0),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        prelude,
    )
    .unwrap();
    let messages: Vec<_> = diags.iter().map(|d| d.message.as_str()).collect();
    assert!(diags.is_empty(), "{messages:?}");
    let output = Output::default();
    let vm = Vm::new(program, registry, Box::new(output.clone()));
    let result = vm.run_main();
    let printed = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();
    result
        .map(|_| printed)
        .map_err(|error| error.into_message())
}

fn run(src: &str) -> Result<String, String> {
    run_files(&[("main.xur", src)])
}

/// A fresh VM over an empty root module, for driving the REPL engine
/// (`ingest`/`promote`/`eval_def`) line by line.
fn repl_vm() -> Vm {
    let registry = Arc::new(xur_std::registry());
    let loader = MemoryFileLoader::new([("<repl>", "")]);
    let (program, diags) = Program::load(
        Path::new("<repl>"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:?}");
    Vm::new(program, registry, Box::new(Output::default()))
}

fn insta_like(actual: Result<String, String>, expected: &str) {
    match actual {
        Ok(actual) if actual == expected => {}
        other => panic!("expected:\n{expected}\nactual:\n{other:?}"),
    }
}

// Small, single-purpose `std::re` examples. The image ones build a PE in
// memory, so they are portable and deterministic; the proc ones read the
// current process, so they only run on the hosts the suite runs on.
fn re_image_example(file: &str, source: &str, expected: &str) {
    assert_eq!(run_files(&[(file, source)]), Ok(expected.into()));
}

/// Runs `src`, returning the raw runtime error (with its notes), with
/// `?` tracing set to `tracing`.
fn run_for_error(src: &str, tracing: bool) -> crate::RuntimeError {
    let registry = Arc::new(xur_std::registry());
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(MemoryFileLoader::new([("main.xur", src)])),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:?}");
    let vm = Vm::new(program, registry, Box::new(Output::default()));
    vm.set_tracing(tracing);
    vm.run_main().unwrap_err()
}

/// Runs `f` with the process working directory at the repo root, serialized
/// against other such tests and restored afterward (even on panic), so the
/// chdir cannot race with or leak into other tests.
fn with_repo_cwd<R>(f: impl FnOnce(&Path) -> R) -> R {
    use std::sync::Mutex;
    static CWD_LOCK: Mutex<()> = Mutex::new(());
    struct Restore(Option<std::path::PathBuf>);
    impl Drop for Restore {
        fn drop(&mut self) {
            if let Some(dir) = self.0.take() {
                let _ = std::env::set_current_dir(dir);
            }
        }
    }
    let _lock = CWD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _restore = Restore(std::env::current_dir().ok());
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    std::env::set_current_dir(repo).expect("failed to chdir to repo root");
    f(repo)
}

/// Runs `src`'s `main` with a JIT event sink installed and returns each event
/// as `"<name> compiled"` or `"<name> fallback: <reason>"`. `main` must succeed.
#[cfg(feature = "jit")]
fn jit_events(src: &str) -> Vec<String> {
    let (events, result) = run_with_jit_events(src);
    assert_eq!(result, Ok(()));
    events
}

/// Runs `src`'s `main` with a JIT event sink installed; returns the events (as
/// in [`jit_events`]) and `main`'s result as its error message, if it raised.
#[cfg(feature = "jit")]
fn run_with_jit_events(src: &str) -> (Vec<String>, Result<(), String>) {
    let registry = Arc::new(xur_std::registry());
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:?}");

    let vm = Vm::new(program, registry, Box::new(Output::default()));
    let events: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let collected = Arc::clone(&events);
    vm.set_jit_events(Box::new(move |event: &crate::JitEvent| {
        let tag = match &event.outcome {
            crate::JitOutcome::Compiled => "compiled".to_owned(),
            crate::JitOutcome::Fallback { reason } => format!("fallback: {reason}"),
        };
        collected
            .lock()
            .unwrap()
            .push(format!("{} {tag}", event.name));
    }));
    let result = vm.run_main().map(|_| ()).map_err(|e| e.into_message());
    let events = events.lock().unwrap().clone();
    (events, result)
}

/// Runs `src`'s `main` and returns both its output and the VM, so a test can
/// inspect per-VM JIT state (unlike the global `JIT_RUNS` counter, this is not
/// racy under parallel test runs).
#[cfg(feature = "jit")]
fn run_and_vm(src: &str) -> (Result<String, String>, Vm) {
    let registry = Arc::new(xur_std::registry());
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:?}");
    let output = Output::default();
    let vm = Vm::new(program, registry, Box::new(output.clone()));
    let result = vm.run_main();
    let printed = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();
    (result.map(|_| printed).map_err(|e| e.into_message()), vm)
}

/// Whether the VM has compiled any function to native code. `#[jit(always)]`
/// records `Some` for a compiled function (and `None` only when codegen is
/// unsupported), so `Some` anywhere proves real compilation happened.
#[cfg(feature = "jit")]
fn any_compiled(vm: &Vm) -> bool {
    vm.shared
        .jit_code
        .read()
        .unwrap()
        .values()
        .any(|c| c.is_some())
}

/// Whether the root-module function `name` was compiled to native code in this
/// VM. Unlike the global `JIT_RUNS` counter, this is per-VM and names the exact
/// function, so a test is neither masked by a sibling's compilation nor fooled
/// when its own function silently bailed.
#[cfg(feature = "jit")]
fn compiled_fn(vm: &Vm, name: &str) -> bool {
    use xur_resolve::{DefKind, Namespace, Res};
    use xur_span::Symbol;
    let program = vm.program();
    let resolutions = program.resolutions();
    let root = resolutions.module_def(program.krate.root);
    let Some(Res::Def(DefKind::Fn, def)) =
        resolutions.lookup(root, Namespace::Value, Symbol::intern(name))
    else {
        panic!("no fn `{name}` in the root module");
    };
    vm.shared
        .jit_code
        .read()
        .unwrap()
        .get(&def)
        .is_some_and(|c| c.is_some())
}

/// A VM for `src`, to call its functions from the host.
fn vm(src: &str) -> Vm {
    let registry = Arc::new(xur_std::registry());
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(MemoryFileLoader::new([("main.xur", src)])),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty());
    Vm::new(program, registry, Box::new(Output::default()))
}
