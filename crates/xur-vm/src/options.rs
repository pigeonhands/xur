//! How a [`Vm`](crate::Vm) is set up: where it prints and what limits it
//! runs under.

use std::fmt;
use std::io::{self, Write};

/// The output streams and limits of a [`Vm`](crate::Vm).
///
/// Start from [`VmOptions::default`] and change the fields that matter:
///
/// ```
/// use xur_vm::VmOptions;
///
/// let mut options = VmOptions::default();
/// options.stdout = Box::new(std::io::sink());
/// options.max_call_depth = 500;
/// options.instruction_budget = Some(1_000_000);
/// ```
#[non_exhaustive]
pub struct VmOptions {
    /// Where `print` and `println` write. The process's stdout by default.
    pub stdout: Box<dyn Write + Send>,
    /// Where `eprint` and `eprintln` write. The process's stderr by default.
    pub stderr: Box<dyn Write + Send>,
    /// How deeply calls may nest before the program is stopped with a
    /// [`DepthExceeded`](xur_runtime::RuntimeErrorKind::DepthExceeded)
    /// error. Each level uses native stack, so the limit has to suit the
    /// stack of the threads that run the program:
    /// [`DEFAULT_MAX_CALL_DEPTH`](crate::DEFAULT_MAX_CALL_DEPTH) suits one
    /// of [`THREAD_STACK_SIZE`](crate::THREAD_STACK_SIZE), and a host that
    /// calls in from a thread with a small stack should lower it.
    pub max_call_depth: usize,
    /// Whether to record where an error passed through `?`, shown if it
    /// reaches the function the host called. On by default.
    pub tracing: bool,
    /// How many bytecode instructions the program may run in total, over
    /// all its threads, before it is stopped with an
    /// [`Interrupted`](xur_runtime::RuntimeErrorKind::Interrupted) error.
    /// `None`, the default, is no limit. A program with a budget is never
    /// compiled to native code, which isn't counted.
    pub instruction_budget: Option<u64>,
}

impl Default for VmOptions {
    fn default() -> Self {
        Self {
            stdout: Box::new(io::stdout()),
            stderr: Box::new(io::stderr()),
            max_call_depth: crate::DEFAULT_MAX_CALL_DEPTH,
            tracing: true,
            instruction_budget: None,
        }
    }
}

impl fmt::Debug for VmOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VmOptions")
            .field("max_call_depth", &self.max_call_depth)
            .field("tracing", &self.tracing)
            .field("instruction_budget", &self.instruction_budget)
            .finish_non_exhaustive()
    }
}

/// Why a [`Vm`](crate::Vm) could not be created.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum VmError {
    /// The program was loaded without a prelude that defines `Option` and
    /// `Result`, whose values cross between scripts and native code.
    MissingLangItems,
}

impl fmt::Display for VmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingLangItems => f.write_str(
                "the program has no prelude that defines `Option` and `Result`; \
                 load it with the standard prelude",
            ),
        }
    }
}

impl std::error::Error for VmError {}
