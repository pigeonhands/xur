//! `xur run`: running a program.

use std::io;
use std::sync::Arc;

use anyhow::{Result, bail};
use xur_resolve::Program;
use xur_runtime::Registry;
use xur_vm::Vm;

use crate::diagnostics;
use crate::load::{fail_on_errors, load_program};
use crate::source::ProgramSource;

/// How to run a program.
#[derive(Debug, Clone)]
pub struct RunOptions {
    /// Show the `?` locations an error passed through on its way to `main`.
    pub tracing: bool,
    /// Print each JIT decision to stderr.
    pub jit_events: bool,
    /// Type-check first, reporting type errors as warnings.
    pub checked: bool,
    /// When checking, also report what is only suspicious.
    pub strict: bool,
    /// The function of the root file to call instead of `main`.
    pub entry: Option<String>,
}

/// Loads the program `source` is the root of and runs its entry function.
/// What a program read from standard input imports or names in a `use` is
/// found from the working directory, which is its project root.
pub fn run(source: &ProgramSource, options: RunOptions) -> Result<()> {
    let (program, registry, diags) = load_program(source)?;
    run_program(program, registry, &source.name(), diags, options)
}

fn run_program(
    program: Program,
    registry: Arc<Registry>,
    root: &str,
    diags: Vec<xur_errors::Diag>,
    options: RunOptions,
) -> Result<()> {
    fail_on_errors(&program.krate.source_map, root, diags, "compile")?;
    if options.checked {
        // Type errors are warnings here: the program may never reach them,
        // and `xur check` is where they fail.
        let warnings = super::check::type_diagnostics(
            &program,
            &registry,
            xur_types::Options {
                strict: options.strict,
            },
            xur_errors::Level::Warning,
        );
        diagnostics::emit(&program.krate.source_map, warnings)?;
    }

    let vm = Vm::new(program, registry, Box::new(io::stdout()));
    vm.set_tracing(options.tracing);
    install_jit_events(&vm, options.jit_events);
    // `XUR_JIT=background` compiles hot code on a thread of its own.
    #[cfg(feature = "jit-background")]
    vm.set_jit_thread(xur_vm::JitThread::from_env_or(xur_vm::JitThread::Calling));
    let result = {
        let _interruptible = crate::interrupt::stops(vm.interrupt_handle());
        crate::stack::on_interpreter_stack(|| {
            crate::profiling::run(|| match &options.entry {
                Some(entry) => vm.run_fn(entry),
                None => Some(vm.run_main()),
            })
        })
    };
    // Whatever happened, what the program printed is shown.
    vm.flush_stdout();
    let Some(result) = result? else {
        let entry = options.entry.as_deref().unwrap_or("main");
        bail!("no function `{entry}` in `{root}`");
    };

    let program = vm.program();
    let source_map = &program.krate.source_map;
    diagnostics::emit(source_map, vm.take_diagnostics())?;
    if let Err(error) = result {
        match error.span() {
            Some(span) => diagnostics::emit(source_map, [error.into_diag(span)])?,
            None => {
                eprintln!("Error: {}", error.message());
                for note in error.notes() {
                    eprintln!("  {note}");
                }
            }
        }
        bail!("`{root}` stopped with a runtime error");
    }
    Ok(())
}

/// Installs the `--jit-events` debugging sink, which prints each JIT decision to
/// stderr. In a build without the `jit` feature it only notes that the flag has
/// no effect.
#[cfg(feature = "jit")]
fn install_jit_events(vm: &Vm, enabled: bool) {
    if !enabled {
        return;
    }
    vm.set_jit_events(Box::new(|event: &xur_vm::JitEvent| match &event.outcome {
        xur_vm::JitOutcome::Compiled => eprintln!(
            "jit: compiled {} (group took {:.2?})",
            event.name, event.group_compile_time
        ),
        xur_vm::JitOutcome::Fallback { reason } => {
            eprintln!("jit: {} stays interpreted: {reason}", event.name)
        }
    }));
}

#[cfg(not(feature = "jit"))]
fn install_jit_events(_vm: &Vm, enabled: bool) {
    if enabled {
        eprintln!("note: `--jit-events` needs the `jit` feature; this build has no JIT");
    }
}
