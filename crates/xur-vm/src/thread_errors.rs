//! Where the error of a thread goes that nothing joined.

use std::io::Write;
use std::sync::{Arc, Mutex, RwLock};

use xur_runtime::lock;

/// Takes the error of a script thread that nothing joined: its message, the
/// script position it was raised at and its notes, as
/// `message (at main.xur:42:9)` and an indented line for each note.
pub type UnjoinedThreadErrorSink = Box<dyn Fn(&str) + Send + Sync>;

/// A program's standard error, shared with its threads' handles, which can
/// outlive the program.
pub(crate) type SharedStderr = Arc<Mutex<Box<dyn Write + Send>>>;

/// Reports the errors of threads nothing joined: to the host's sink, or on
/// the program's standard error if it has none.
pub(crate) struct UnjoinedThreadErrors {
    stderr: SharedStderr,
    sink: RwLock<Option<Arc<UnjoinedThreadErrorSink>>>,
}

impl UnjoinedThreadErrors {
    pub(crate) fn new(stderr: SharedStderr) -> Self {
        Self {
            stderr,
            sink: RwLock::new(None),
        }
    }

    pub(crate) fn set_sink(&self, sink: UnjoinedThreadErrorSink) {
        *crate::write(&self.sink) = Some(Arc::new(sink));
    }

    /// Reports the error described as `error`, of a thread nothing joined.
    pub(crate) fn report(&self, error: &str) {
        self.report_in("a thread nothing joined", error);
    }

    /// Reports the error described as `error`, raised in `place`: standard
    /// error says so, the sink is given the error alone.
    pub(crate) fn report_in(&self, place: &str, error: &str) {
        let sink = crate::read(&self.sink).clone();
        match sink {
            Some(sink) => sink(error),
            None => {
                let mut stderr = lock(&self.stderr);
                // One write, so that no other line lands inside it. With
                // standard error gone there is nowhere left to say so.
                let line = format!("error in {place}: {error}\n");
                let _ = stderr.write_all(line.as_bytes());
                let _ = stderr.flush();
            }
        }
    }
}
