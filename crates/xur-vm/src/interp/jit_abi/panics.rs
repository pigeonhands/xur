//! Keeping a panic from unwinding through compiled code.
//!
//! Compiled code has no unwind tables a panic could cross, and a panic that
//! leaves an `extern "C"` function stops the process. A helper that can run
//! code the embedder registered (a native function, a native type's method
//! or `Drop`) therefore catches a panic, keeps it here, and reports an
//! error, which takes the compiled function out through its ordinary error
//! path (dropping what it owns). Once the compiled entry has returned, its
//! caller takes the panic back with [`take_panic`] and resumes it, so the
//! embedder sees the panic it would have seen from the interpreter.

use std::any::Any;
use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};

use super::*;

thread_local! {
    /// The panic a helper caught on this thread, until the compiled entry
    /// it happened under returns.
    static CAUGHT_PANIC: RefCell<Option<Box<dyn Any + Send>>> = const { RefCell::new(None) };
}

/// Keeps `panic` for [`take_panic`]. A second one while the first is still
/// on its way out (from a `Drop` on the error path, say) is discarded: the
/// first is the one the interpreter would have unwound with.
fn keep_panic(panic: Box<dyn Any + Send>) {
    CAUGHT_PANIC.with(|caught| {
        let mut caught = caught.borrow_mut();
        if caught.is_none() {
            *caught = Some(panic);
        }
    });
}

/// The panic a helper caught since the last call, for the caller of a
/// compiled entry to resume once the entry has returned.
pub(in crate::interp) fn take_panic() -> Option<Box<dyn Any + Send>> {
    CAUGHT_PANIC.with(|caught| caught.borrow_mut().take())
}

/// Runs the body of a helper that reports failure by writing an error to
/// `*out` and returning `failed`. A panic in it is kept for [`take_panic`]
/// and reported as such a failure.
pub(super) fn guarded(out: *mut u8, failed: u8, helper: impl FnOnce() -> u8) -> u8 {
    match catch_unwind(AssertUnwindSafe(helper)) {
        Ok(answer) => answer,
        Err(panic) => {
            keep_panic(panic);
            // SAFETY: `out` is the caller's result slot, which the compiled
            // code reads only after a helper reports failure. A helper
            // writes it as its last step, so it holds nothing to drop here.
            unsafe {
                (out as *mut RunResult<Value>)
                    .write(Err(RuntimeError::new("a native function panicked")));
            }
            failed
        }
    }
}

/// Runs the body of a helper that cannot report failure. A panic in it is
/// kept for [`take_panic`]; the compiled code carries on to its next
/// failing helper or its return.
pub(super) fn guarded_infallible(helper: impl FnOnce()) {
    if let Err(panic) = catch_unwind(AssertUnwindSafe(helper)) {
        keep_panic(panic);
    }
}
