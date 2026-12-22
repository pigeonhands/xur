//! `xur run`: running a program.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use anyhow::{Result, bail};
use xur_resolve::Program;
use xur_runtime::Registry;
use xur_span::OverlayFileLoader;
use xur_vm::Vm;

use crate::diagnostics;
use crate::load::{fail_on_errors, load_program};

/// The interpreter's stack. Deep recursion in a Xur program recurses in the
/// interpreter too.
const STACK_SIZE: usize = 256 << 20;

/// How to run a program.
#[derive(Debug, Clone, Copy)]
pub struct RunOptions {
    /// Show the `?` locations an error passed through on its way to `main`.
    pub tracing: bool,
    /// Print each JIT decision to stderr.
    pub jit_events: bool,
    /// Type-check first, reporting type errors as warnings.
    pub checked: bool,
}

/// Loads the program rooted at `path` and runs its `main` function.
pub fn run(path: &Path, options: RunOptions) -> Result<()> {
    let (program, registry, diags) = load_program(path)?;
    run_program(
        program,
        registry,
        &path.display().to_string(),
        diags,
        options,
    )
}

/// Runs an in-memory source as if it were the file `path`, which need not
/// exist. Every other file is read from disk: what the source imports or
/// names in a `use` is found from `path`'s directory, which is also its
/// project root, so for a bare name such as `<stdin>` the working directory.
pub fn run_source(path: PathBuf, src: String, options: RunOptions) -> Result<()> {
    let registry = Arc::new(xur_std::registry());
    let natives = Box::new(Arc::clone(&registry));
    let name = path.display().to_string();
    let loader = Box::new(OverlayFileLoader::new(HashMap::from([(path.clone(), src)])));
    let (program, diags) = Program::load(&path, loader, natives, Some(xur_std::PRELUDE))
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    run_program(program, registry, &name, diags, options)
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
            xur_types::Options::default(),
            xur_errors::Level::Warning,
        );
        diagnostics::emit(&program.krate.source_map, warnings)?;
    }

    let vm = Vm::new(program, registry, Box::new(io::stdout()));
    vm.set_tracing(options.tracing);
    install_jit_events(&vm, options.jit_events);
    let result = thread::scope(|scope| {
        thread::Builder::new()
            .name("main".to_owned())
            .stack_size(STACK_SIZE)
            .spawn_scoped(scope, || crate::profiling::run(|| vm.run_main()))
            .map(|handle| handle.join())
    });
    let result = match result {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => bail!("the interpreter panicked"),
        Err(error) => bail!("couldn't start the interpreter: {error}"),
    };

    vm.flush_stdout();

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
        xur_vm::JitOutcome::Compiled => eprintln!("jit: compiled {}", event.name),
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
