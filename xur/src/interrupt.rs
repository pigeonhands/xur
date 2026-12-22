//! Ctrl-C stops the running program, not the process.
//!
//! While a program runs, an interrupt asks its `Vm` to stop: the program
//! ends with an error, its output is flushed and the command reports it,
//! or the REPL goes back to its prompt. A second interrupt while the first
//! is still pending, or one when no program is running, exits at once.

use std::sync::{Mutex, Once, PoisonError};

use xur_vm::InterruptHandle;

/// What a process killed by an interrupt exits with: 128 plus the signal.
const INTERRUPTED_EXIT_CODE: i32 = 130;

/// The program an interrupt stops.
static RUNNING: Mutex<Option<InterruptHandle>> = Mutex::new(None);

/// Marks a program as the one running until it is dropped.
pub struct Running(());

/// Makes an interrupt stop the program of `handle` for as long as the
/// returned guard lives.
pub fn stops(handle: InterruptHandle) -> Running {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        // If the handler cannot be set, an interrupt ends the process as
        // it does without one.
        let _ = ctrlc::set_handler(|| {
            let running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
            match &*running {
                Some(handle) if !handle.is_interrupted() => handle.interrupt(),
                Some(_) | None => std::process::exit(INTERRUPTED_EXIT_CODE),
            }
        });
    });
    *RUNNING.lock().unwrap_or_else(PoisonError::into_inner) = Some(handle);
    Running(())
}

impl Drop for Running {
    fn drop(&mut self) {
        *RUNNING.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}
