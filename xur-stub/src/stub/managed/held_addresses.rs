//! Work that holds the addresses of Mono objects.
//!
//! Mono does not wait for a script's thread when it collects: the thread is
//! in native code as far as the runtime knows. So an object's address the
//! thread has is good only while the runtime counts it as running managed
//! code, which it is for the length of one call. A call made of several (the
//! arguments' addresses read, the method invoked, its result rooted) has to
//! be one such stretch, or a collection in between moves the objects.

use std::any::Any;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

use hao_runtime::Runtime;

/// What [`run`] is given: the work, and how it ended.
struct Work<F, R> {
    work: Option<F>,
    outcome: Option<Result<R, Box<dyn Any + Send>>>,
}

/// Runs `work` as one stretch of managed code of the Mono `runtime`: the
/// collector waits for it, and neither moves nor frees an object whose
/// address it has in a local. It must not wait for another thread that may
/// be waiting for a collection.
pub(crate) fn with_addresses_held<R>(
    runtime: &Runtime,
    work: impl FnOnce() -> R,
) -> Result<R, hao_runtime::Error> {
    let mut call = Work {
        work: Some(work),
        outcome: None,
    };
    let entry = entry_for(&call);
    // SAFETY: `entry` is `run` for the type of `call`, a function taking one
    // pointer and returning nothing, and `call` outlives it. The runtime
    // calls it as it calls a compiled method: directly, with the thread
    // counted as running managed code.
    unsafe { runtime.call::<_, ()>(entry, ((&raw mut call).cast::<c_void>(),)) }?;
    match call.outcome {
        Some(Ok(returned)) => Ok(returned),
        Some(Err(panic)) => resume_unwind(panic),
        None => Err(hao_runtime::Error::Other(
            "the runtime did not make the call".to_owned(),
        )),
    }
}

/// The address of [`run`] for the type of `call`.
fn entry_for<F: FnOnce() -> R, R>(_call: &Work<F, R>) -> usize {
    let entry: unsafe extern "C" fn(*mut c_void) = run::<F, R>;
    entry as usize
}

/// # Safety
/// `call` is a live `Work<F, R>` nothing else uses.
unsafe extern "C" fn run<F: FnOnce() -> R, R>(call: *mut c_void) {
    // SAFETY: the caller's contract.
    let call = unsafe { &mut *call.cast::<Work<F, R>>() };
    if let Some(work) = call.work.take() {
        // A panic must not unwind into the runtime's frames.
        call.outcome = Some(catch_unwind(AssertUnwindSafe(work)));
    }
}
