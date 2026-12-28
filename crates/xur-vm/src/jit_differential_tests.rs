//! Differential tests for the JIT: each program runs twice, once with its
//! `#[jit(always)]` functions (and any hot closure) compiled and once with
//! nothing compiled (`#![disable_jit]`), and must print the same output and
//! raise the same error: its message, its kind, and the source it points at.
//!
//! Each case also names the functions that must compile, so a silent fallback
//! to the interpreter can't make a case pass without testing the JIT.

use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

use xur_resolve::Program;
use xur_span::MemoryFileLoader;

use crate::{JitEvent, JitOutcome, Vm};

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

/// What one run of a program did: its printed output, its error (if `main`
/// raised), and the JIT's decisions as `name compiled` / `name fallback: why`.
struct RunOutcome {
    printed: String,
    error: Option<Raised>,
    events: Vec<String>,
}

/// An error `main` raised, as a run is compared by.
#[derive(Debug, PartialEq)]
struct Raised {
    message: String,
    kind: xur_runtime::RuntimeErrorKind,
    /// Where it happened, as `file:line:col`, and the source text there.
    place: Option<(String, String)>,
}

/// Runs the program made of `files`, the first being the one with `main`,
/// on a thread with a large stack: the interpreter recurses on the host
/// stack, and a deep-recursion case must reach its own depth limit.
fn run_files(files: &[(&str, String)]) -> RunOutcome {
    let files: Vec<(String, String)> = files
        .iter()
        .map(|(path, src)| ((*path).to_owned(), src.clone()))
        .collect();
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || run_files_here(&files))
        .unwrap()
        .join()
        .unwrap()
}

fn run_files_here(files: &[(String, String)]) -> RunOutcome {
    let registry = Arc::new(xur_std::registry());
    crate::test_memory::register(&registry);
    let loader = MemoryFileLoader::new(
        files
            .iter()
            .map(|(path, src)| (path.as_str(), src.as_str())),
    );
    let (program, diags) = Program::load(
        Path::new(&files[0].0),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:?}\n{files:?}");
    let output = Output::default();
    let vm = Vm::new(program, registry, Box::new(output.clone()));
    let events: Arc<Mutex<Vec<String>>> = Arc::default();
    let collected = Arc::clone(&events);
    vm.set_jit_events(Box::new(move |event: &JitEvent| {
        let tag = match &event.outcome {
            JitOutcome::Compiled => "compiled".to_owned(),
            JitOutcome::Fallback { reason } => format!("fallback: {reason}"),
        };
        collected
            .lock()
            .unwrap()
            .push(format!("{} {tag}", event.name));
    }));
    let error = vm.run_main().err().map(|error| {
        let program = vm.program();
        let source_map = &program.krate.source_map;
        Raised {
            kind: error.kind(),
            place: error.span().map(|span| {
                (
                    source_map.describe_pos(span),
                    source_map.slice(span).to_owned(),
                )
            }),
            message: error.into_message(),
        }
    });
    let printed = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();
    let events = events.lock().unwrap().clone();
    RunOutcome {
        printed,
        error,
        events,
    }
}

/// Runs `src` compiled and interpreted, asserts both behave the same and that
/// every function in `must_compile` was compiled; returns the printed output.
fn same_compiled_and_interpreted(src: &str, must_compile: &[&str]) -> String {
    same_compiled_and_interpreted_files(&[("main.xur", src)], must_compile)
}

/// [`same_compiled_and_interpreted`] for a program of several files, the
/// first being the one with `main`.
fn same_compiled_and_interpreted_files(files: &[(&str, &str)], must_compile: &[&str]) -> String {
    let as_written: Vec<(&str, String)> = files
        .iter()
        .map(|(path, src)| (*path, (*src).to_owned()))
        .collect();
    let compiled = run_files(&as_written);
    // `#![disable_jit]` also stops hot closures and functions compiling.
    // Neither edit moves anything to another line or column (but on the
    // first line), so both runs name the same places.
    let never_compiled: Vec<(&str, String)> = files
        .iter()
        .enumerate()
        .map(|(index, (path, src))| {
            let src = src.replace("#[jit(always)]", "#[jit(never)] ");
            let prefix = if index == 0 { "#![disable_jit]" } else { "" };
            (*path, format!("{prefix}{src}"))
        })
        .collect();
    let interpreted = run_files(&never_compiled);
    assert!(
        interpreted.events.is_empty(),
        "the interpreted run compiled something: {:?}",
        interpreted.events
    );
    for name in must_compile {
        assert!(
            compiled
                .events
                .iter()
                .any(|e| e == &format!("{name} compiled")),
            "`{name}` should compile; events: {:?}",
            compiled.events
        );
    }
    assert_eq!(
        (&compiled.printed, &compiled.error),
        (&interpreted.printed, &interpreted.error),
        "compiled (left) and interpreted (right) runs differ; events: {:?}",
        compiled.events
    );
    compiled.printed
}

/// Declares a differential test: the program, the functions that must compile,
/// and the output both runs must print.
macro_rules! differential {
    ($name:ident, [$($compiled:literal),* $(,)?], $expected:expr, $src:expr $(,)?) => {
        #[test]
        fn $name() {
            let printed = same_compiled_and_interpreted($src, &[$($compiled),*]);
            assert_eq!(printed, $expected);
        }
    };
}

mod built_values;
mod calls;
mod closures_and_untyped;
mod control_flow_and_strings;
mod data;
mod direct_access;
mod float_types;
mod keep_type;
mod literals_and_methods;
mod loops;
mod numbers;
mod pointers;
mod running_loops;
mod typed_literals;
mod typed_values;
mod undecided_lists;
