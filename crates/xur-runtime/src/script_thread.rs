//! Threads that run script code, whose error is either given to the one
//! that joins them or reported, and never lost.

use std::any::Any;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::thread::{Builder, JoinHandle};

use crate::{RunResult, RuntimeError, Value};

/// Reports a thread's error, once it is certain that nothing will join the
/// thread.
pub type UnjoinedErrorReport = Box<dyn FnOnce() + Send>;

/// What the function a thread ran returned.
#[derive(Debug)]
pub struct ThreadValue {
    /// The value, which [`join`](ScriptThread::join) gives.
    pub value: Value,
    /// The error to report if nothing joins the thread, for a value that
    /// says the function failed: an `Err(..)`.
    pub error: Option<RuntimeError>,
}

impl From<Value> for ThreadValue {
    fn from(value: Value) -> Self {
        Self { value, error: None }
    }
}

/// A thread that runs script code. [`join`](Self::join) gives its result.
///
/// Dropped without a join, the thread runs on; should it fail, or have
/// failed, its error is reported by what [`start`](Self::start) was given.
///
/// ```
/// use std::sync::mpsc::channel;
/// use xur_runtime::{RuntimeError, ScriptThread, Value};
///
/// let start = |reports: std::sync::mpsc::Sender<String>| {
///     ScriptThread::start(
///         64 << 10,
///         || Err(RuntimeError::new("no such file")),
///         move |error| {
///             let text = error.message().to_owned();
///             Some(Box::new(move || reports.send(text).unwrap()))
///         },
///     )
///     .unwrap()
/// };
/// let (reports, reported) = channel();
/// assert!(start(reports.clone()).join().is_err());
/// drop(start(reports));
/// assert_eq!(reported.iter().collect::<Vec<_>>(), ["no such file"]);
/// ```
#[derive(Debug)]
pub struct ScriptThread(JoinHandle<ThreadEnd>);

/// How a thread ended. The thread and its handle share the one there is, and
/// the later of the two to be done with it drops it: whichever that is, an
/// error nobody took is reported then, once.
struct ThreadEnd {
    result: Option<RunResult<Value>>,
    report: Option<UnjoinedErrorReport>,
}

impl Drop for ThreadEnd {
    fn drop(&mut self) {
        if let Some(report) = self.report.take() {
            // A report that panics is not worth the process: the end of a
            // thread is dropped where nothing may unwind.
            let _ = catch_unwind(AssertUnwindSafe(report));
        }
    }
}

impl ScriptThread {
    /// Runs `run` on a new thread with a stack of `stack_size` bytes.
    ///
    /// When it fails, or returns a [`ThreadValue`] with an error,
    /// `prepare_report` is called with the error, on the thread, and gives
    /// what reports it if nothing joins the thread (`None` for an error not
    /// worth a report). A panic is an error too.
    pub fn start(
        stack_size: usize,
        run: impl FnOnce() -> RunResult<ThreadValue> + Send + 'static,
        prepare_report: impl FnOnce(&RuntimeError) -> Option<UnjoinedErrorReport> + Send + 'static,
    ) -> io::Result<Self> {
        Builder::new()
            .stack_size(stack_size)
            .spawn(move || match catch_unwind(AssertUnwindSafe(run)) {
                Ok(Ok(ThreadValue { value, error })) => ThreadEnd {
                    report: error.as_ref().and_then(prepare_report),
                    result: Some(Ok(value)),
                },
                Ok(Err(error)) => ThreadEnd {
                    report: prepare_report(&error),
                    result: Some(Err(error)),
                },
                Err(payload) => {
                    let error = RuntimeError::new("the thread panicked");
                    let described = match panic_message(&*payload) {
                        Some(message) => {
                            RuntimeError::new(format!("{}: {message}", error.message()))
                        }
                        None => error.clone(),
                    };
                    ThreadEnd {
                        report: prepare_report(&described),
                        result: Some(Err(error)),
                    }
                }
            })
            .map(Self)
    }

    /// Waits for the thread to end, and gives its result.
    pub fn join(self) -> RunResult<Value> {
        let panicked = || RuntimeError::new("the thread panicked");
        let mut end = self.0.join().map_err(|_| panicked())?;
        end.report = None;
        end.result.take().unwrap_or_else(|| Err(panicked()))
    }
}

/// What a panic said, if it said anything as text.
fn panic_message(payload: &(dyn Any + Send)) -> Option<&str> {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
}
