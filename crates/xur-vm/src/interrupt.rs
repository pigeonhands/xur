//! Stopping a running program from outside.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use xur_runtime::{RunResult, RuntimeError, RuntimeErrorKind};

/// Asks a [`Vm`](crate::Vm)'s program to stop. Cheap to clone, and usable
/// from any thread or a signal handler's helper thread.
///
/// The program checks for the request at every call and every time a loop
/// goes round, and stops with an
/// [`Interrupted`](RuntimeErrorKind::Interrupted) error. Code compiled to
/// native code checks only where it calls back into the interpreter.
///
/// The request stays in force until [`clear`](Self::clear): every thread of
/// the program stops, and anything started afterwards stops at once. A host
/// that goes on using the `Vm`, like a REPL after Ctrl-C, clears it first.
#[derive(Clone, Debug)]
pub struct InterruptHandle(Arc<AtomicBool>);

impl InterruptHandle {
    /// Asks the program to stop.
    pub fn interrupt(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Whether a stop has been asked for and not cleared.
    pub fn is_interrupted(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    /// Withdraws the request, so the `Vm` can run code again.
    pub fn clear(&self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

/// What can stop a program from outside: an interrupt request and an
/// instruction budget.
pub(crate) struct Limits {
    interrupted: Arc<AtomicBool>,
    /// The instructions the program may still run, if it has a budget.
    remaining_instructions: Option<AtomicU64>,
}

impl Limits {
    pub(crate) fn new(instruction_budget: Option<u64>) -> Self {
        Self {
            interrupted: Arc::new(AtomicBool::new(false)),
            remaining_instructions: instruction_budget.map(AtomicU64::new),
        }
    }

    pub(crate) fn handle(&self) -> InterruptHandle {
        InterruptHandle(Arc::clone(&self.interrupted))
    }

    /// The flag an interrupt request sets.
    pub(crate) fn interrupted(&self) -> &AtomicBool {
        &self.interrupted
    }

    /// Whether the program has an instruction budget.
    pub(crate) fn is_budgeted(&self) -> bool {
        self.remaining_instructions.is_some()
    }

    /// Takes `count` instructions from the budget, or fails if fewer are
    /// left. Does nothing for a program without a budget.
    pub(crate) fn charge(&self, count: u64) -> RunResult<()> {
        let Some(remaining) = &self.remaining_instructions else {
            return Ok(());
        };
        let spent = remaining.try_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
            left.checked_sub(count)
        });
        match spent {
            Ok(_) => Ok(()),
            Err(_) => {
                // Nothing more runs on any thread.
                remaining.store(0, Ordering::Relaxed);
                Err(RuntimeError::of_kind(
                    RuntimeErrorKind::Interrupted,
                    "the program used up its instruction budget",
                ))
            }
        }
    }
}

/// The error a program stops with when it was asked to.
#[cold]
pub(crate) fn interrupted() -> RuntimeError {
    RuntimeError::of_kind(RuntimeErrorKind::Interrupted, "the program was interrupted")
}
