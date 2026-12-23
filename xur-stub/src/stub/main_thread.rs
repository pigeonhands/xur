//! Script closures handed to an engine's main thread.
//!
//! Each frontend with a main-thread queue offers `dispatch(callback)` (queue
//! and return) and `dispatch_call(callback)` (run, wait, return the result).
//! The two are the same for every engine but for the queue they hand the
//! closure to, which a frontend names with a [`MainThread`].

use std::fmt::Display;

use xur_runtime::marshal::{Dyn, Raise, XurFn, desc};
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{RunResult, RuntimeError, Value};

/// An engine's main-thread queue.
pub(crate) trait MainThread: 'static {
    /// The engine's name in a logged callback error.
    const ENGINE: &'static str;
    /// Why the queue didn't take a closure.
    type Error: Display;

    /// Has the log say so when nothing runs the queue (see
    /// [`queue_watch`](crate::stub::queue_watch)). Called before each closure
    /// is handed over; only the first call does anything.
    fn watch();

    /// Hands `job` to the main thread and returns at once.
    fn queue(job: impl FnOnce() + Send + 'static) -> Result<(), Self::Error>;

    /// Runs `job` on the main thread and waits for its result.
    fn call(
        job: impl FnOnce() -> RunResult<Value> + Send + 'static,
    ) -> Result<RunResult<Value>, Self::Error>;
}

/// Queues `callback` for the main thread of `M`. An error the callback
/// raises there has no caller to go to, so it is logged.
pub(crate) fn dispatch<M: MainThread>(callback: XurFn<fn()>) -> Raise<()> {
    M::watch();
    M::queue(move || {
        if let Err(e) = callback.call() {
            crate::log_error(format_args!(
                "{} dispatch callback error: {}",
                M::ENGINE,
                e.message()
            ));
        }
    })
    .map_err(|e| RuntimeError::new(e.to_string()))
    .into()
}

/// Runs `callback` on the main thread of `M`, waits for it, and returns its
/// result.
pub(crate) fn dispatch_call<M: MainThread>(
    callback: XurFn<fn() -> Dyn<desc::T>>,
) -> Raise<Dyn<desc::T>> {
    call::<M>(move || callback.call().map(|value| value.0))
        .map(Dyn::new)
        .into()
}

/// Runs `job` on the main thread of `M` and waits for its result.
pub(crate) fn call<M: MainThread>(
    job: impl FnOnce() -> RunResult<Value> + Send + 'static,
) -> RunResult<Value> {
    M::watch();
    M::call(job).map_err(|e| RuntimeError::new(e.to_string()))?
}

/// Registers `dispatch` and `dispatch_call` for the main thread of `M`.
pub(crate) fn register<M: MainThread>(m: &mut ModuleBuilder<'_>) {
    m.named_function("dispatch", &["callback"], dispatch::<M>);
    m.named_function("dispatch_call", &["callback"], dispatch_call::<M>);
}
