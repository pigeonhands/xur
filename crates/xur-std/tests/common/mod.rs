//! Runs xur programs against `std`, for tests that check what a script sees.
#![allow(dead_code)]

use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

use xur_resolve::Program;
use xur_span::MemoryFileLoader;
use xur_vm::Vm;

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

/// Runs `source` as the program's only file over `registry`, returning what
/// it printed, or the runtime error's message.
pub fn run_with(registry: xur_runtime::Registry, source: &str) -> Result<String, String> {
    run_capturing(registry, source).0
}

/// `run_with`, and what the program wrote to its standard error.
pub fn run_capturing(
    registry: xur_runtime::Registry,
    source: &str,
) -> (Result<String, String>, String) {
    let registry = Arc::new(registry);
    let loader = MemoryFileLoader::new([("main.xur", source)]);
    let (program, diagnostics) = Program::load(
        Path::new("main.xur"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    let messages: Vec<_> = diagnostics.iter().map(|d| d.message.as_str()).collect();
    assert!(diagnostics.is_empty(), "{messages:?}");
    let output = Output::default();
    let vm = Vm::new(program, registry, Box::new(output.clone()));
    let errors = Output::default();
    vm.set_stderr(Box::new(errors.clone()));
    let result = vm.run_main();
    let text = |output: &Output| String::from_utf8(output.0.lock().unwrap().clone()).unwrap();
    let result = result
        .map(|_| text(&output))
        .map_err(|error| error.into_message());
    (result, text(&errors))
}

/// `run_with` over the standard library alone.
pub fn run(source: &str) -> Result<String, String> {
    run_with(xur_std::registry(), source)
}

/// Runs `source` and returns what it printed, failing the test on a runtime
/// error.
pub fn output(source: &str) -> String {
    match run(source) {
        Ok(printed) => printed,
        Err(error) => panic!("the program failed: {error}"),
    }
}

/// Runs `source` and returns its runtime error, failing the test if it
/// finished.
pub fn error(source: &str) -> String {
    match run(source) {
        Ok(printed) => panic!("the program finished and printed {printed:?}"),
        Err(error) => error,
    }
}

/// `run`, failing the test when the program has not finished within
/// `seconds` (a deadlock would otherwise hang the test run).
pub fn run_within(seconds: u64, source: &str) -> Result<String, String> {
    let (sender, receiver) = std::sync::mpsc::channel();
    let source = source.to_owned();
    std::thread::spawn(move || {
        let _ = sender.send(run(&source));
    });
    receiver
        .recv_timeout(std::time::Duration::from_secs(seconds))
        .unwrap_or_else(|_| panic!("the program did not finish within {seconds}s"))
}
